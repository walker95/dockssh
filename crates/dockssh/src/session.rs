//! SSH session layer: connect and authenticate, enforce the host key policy,
//! open direct-streamlocal channels to the remote Docker socket, and read
//! `/info` for the Swarm check.

use std::{
    fmt,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use dockssh_core::HostKeyPolicy;
use russh::{
    client::{self, Handle},
    keys::{
        decode_secret_key,
        known_hosts::{check_known_hosts_path, learn_known_hosts_path},
        HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate,
    },
    ChannelStream,
};
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

/// Everything needed to open one SSH session to one target.
#[derive(Debug, Clone)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub key_path: PathBuf,
    /// Uid that owns the tunnel. The key must be owned by it, unless it is 0 (root).
    pub owner_uid: u32,
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}:{}", self.user, self.host, self.port)
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub known_hosts: PathBuf,
    pub connect_timeout: Duration,
    pub channel_timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    KeyFile(String),
    HostKey(String),
    Auth(String),
    Timeout(&'static str),
    Connect(String),
    Remote(String),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionError::KeyFile(m) => write!(f, "ssh key: {m}"),
            SessionError::HostKey(m) => write!(f, "host key: {m}"),
            SessionError::Auth(m) => write!(f, "authentication: {m}"),
            SessionError::Timeout(what) => write!(f, "timed out: {what}"),
            SessionError::Connect(m) => write!(f, "connect: {m}"),
            SessionError::Remote(m) => write!(f, "remote: {m}"),
        }
    }
}

/// Rejects a private key that is a symlink, not a regular file, or readable
/// by group or others. Checked before any network traffic.
pub fn check_key_file(path: &Path, owner_uid: u32) -> Result<(), SessionError> {
    let md = std::fs::symlink_metadata(path)
        .map_err(|e| SessionError::KeyFile(format!("{}: {e}", path.display())))?;
    if md.file_type().is_symlink() {
        return Err(SessionError::KeyFile(format!(
            "{} is a symlink",
            path.display()
        )));
    }
    if !md.is_file() {
        return Err(SessionError::KeyFile(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    // Only the tunnel's owner may use the key. Root may use any key.
    use std::os::unix::fs::MetadataExt;
    if owner_uid != 0 && md.uid() != owner_uid {
        return Err(SessionError::KeyFile(format!(
            "{} is owned by uid {}, not by uid {owner_uid}; only the owner or root may use it",
            path.display(),
            md.uid()
        )));
    }
    if md.permissions().mode() & 0o077 != 0 {
        return Err(SessionError::KeyFile(format!(
            "{} is readable by group or others; use chmod 600",
            path.display()
        )));
    }
    Ok(())
}

/// Reads and decodes a tunnel's private key.
///
/// The file is opened with O_NOFOLLOW, so a symlink at the path is refused. Owner and
/// mode are checked on the open file descriptor, and the key is decoded from the bytes
/// read through that same descriptor. A path check followed by a separate open would
/// let the owner swap the path for a symlink to another user's key in between.
pub fn read_key(path: &Path, owner_uid: u32) -> Result<russh::keys::PrivateKey, SessionError> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    // O_NOFOLLOW is 0o400000 on Linux for x86_64 and aarch64, the only targets we build.
    const O_NOFOLLOW: i32 = 0o400000;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW)
        .open(path)
        .map_err(|e| SessionError::KeyFile(format!("{}: {e}", path.display())))?;
    let md = file
        .metadata()
        .map_err(|e| SessionError::KeyFile(format!("{}: {e}", path.display())))?;
    if !md.is_file() {
        return Err(SessionError::KeyFile(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    if owner_uid != 0 && md.uid() != owner_uid {
        return Err(SessionError::KeyFile(format!(
            "{} is owned by uid {}, not by uid {owner_uid}; only the owner or root may use it",
            path.display(),
            md.uid()
        )));
    }
    if md.permissions().mode() & 0o077 != 0 {
        return Err(SessionError::KeyFile(format!(
            "{} is readable by group or others; use chmod 600",
            path.display()
        )));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| SessionError::KeyFile(format!("{}: {e}", path.display())))?;
    decode_secret_key(&text, None)
        .map_err(|e| SessionError::KeyFile(format!("{}: {e}", path.display())))
}

/// Captures why the host key check failed, because russh reports only a
/// generic error.
type RejectSlot = Arc<StdMutex<Option<String>>>;

pub struct ClientHandler {
    target: Target,
    policy: HostKeyPolicy,
    known_hosts: PathBuf,
    /// Other trust stores that count as known, such as the tunnel owner's ~/.ssh/known_hosts.
    extra_known_hosts: Vec<PathBuf>,
    reject: RejectSlot,
}

impl ClientHandler {
    fn refuse(&self, why: String) -> Result<bool, russh::Error> {
        *self.reject.lock().unwrap() = Some(why);
        Ok(false)
    }
}

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = server_key else {
            return self.refuse("certificate host keys are not supported".into());
        };
        let fp = key.fingerprint(HashAlg::Sha256).to_string();
        let host = self.target.host.as_str();
        let port = self.target.port;

        // Every trust store is checked. A key that changed in any of them is refused.
        // A key found in any of them is trusted. That is the same trust `ssh` uses
        // for the owner, so the owner does not have to pin the host twice.
        let mut trusted = false;
        let stores: Vec<&PathBuf> = std::iter::once(&self.known_hosts)
            .chain(self.extra_known_hosts.iter())
            .collect();
        for store in stores {
            match check_known_hosts_path(host, port, key, store) {
                Ok(true) => trusted = true,
                Ok(false) => {}
                Err(russh::keys::Error::KeyChanged { line }) => {
                    return self.refuse(format!(
                        "host key for {host}:{port} changed (line {line} of {}); refusing to connect. Presented {fp}",
                        store.display()
                    ));
                }
                // A store that does not exist or cannot be read simply does not vouch for the key.
                Err(_) => {}
            }
        }
        if trusted {
            return Ok(true);
        }
        match self.policy {
            HostKeyPolicy::AcceptNew => {
                if let Err(e) = learn_known_hosts_path(host, port, key, &self.known_hosts) {
                    return self.refuse(format!("cannot record new host key: {e}"));
                }
                tracing::warn!(host, port, fingerprint = %fp, "recorded new host key (accept-new)");
                Ok(true)
            }
            HostKeyPolicy::Strict => self.refuse(format!(
                "unknown host key {fp} for {host}:{port}; add it to {} or to the owner's ~/.ssh/known_hosts, or use accept-new",
                self.known_hosts.display()
            )),
        }
    }
}

pub type Session = Handle<ClientHandler>;

/// Opens one authenticated SSH session. Bounded by `connect_timeout` for the
/// TCP connect and the handshake together.
pub async fn connect(
    target: &Target,
    policy: HostKeyPolicy,
    settings: &Settings,
) -> Result<Session, SessionError> {
    let started = std::time::Instant::now();
    tracing::debug!(target = %target, ?policy, connect_timeout_ms = settings.connect_timeout.as_millis() as u64, "ssh connect start");
    let key = read_key(&target.key_path, target.owner_uid)?;

    let reject: RejectSlot = Arc::new(StdMutex::new(None));
    let handler = ClientHandler {
        target: target.clone(),
        policy,
        known_hosts: settings.known_hosts.clone(),
        extra_known_hosts: owner_known_hosts(target.owner_uid).into_iter().collect(),
        reject: Arc::clone(&reject),
    };
    // A larger window keeps a high-latency link full: throughput is bounded by
    // window / round-trip time. 16 MiB is about 1 Gbit/s at 130 ms RTT.
    let config = Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        window_size: 16 * 1024 * 1024,
        // Must stay below the TCP segment size (65535), or russh logs an error on connect.
        maximum_packet_size: 32 * 1024,
        nodelay: true,
        ..Default::default()
    });

    let connecting = client::connect(config, (target.host.as_str(), target.port), handler);
    let mut session = match timeout(settings.connect_timeout, connecting).await {
        Err(_) => return Err(SessionError::Timeout("tcp connect and ssh handshake")),
        Ok(Err(e)) => {
            if let Some(why) = reject.lock().unwrap().take() {
                crate::log::notice!(target = %target, reason = %why, "host key refused");
                return Err(SessionError::HostKey(why));
            }
            return Err(SessionError::Connect(format!("{target}: {e}")));
        }
        Ok(Ok(s)) => s,
    };

    let key = PrivateKeyWithHashAlg::new(Arc::new(key), None);
    let result = session
        .authenticate_publickey(&target.user, key)
        .await
        .map_err(|e| SessionError::Auth(format!("{target}: {e}")))?;
    if !result.success() {
        return Err(SessionError::Auth(format!("{target}: public key rejected")));
    }
    tracing::debug!(target = %target, elapsed_ms = started.elapsed().as_millis() as u64, "ssh session authenticated");
    Ok(session)
}

/// Opens a `direct-streamlocal@openssh.com` channel to the remote Unix socket.
pub async fn open_stream(
    session: &Session,
    remote_sock: &str,
    limit: Duration,
) -> Result<ChannelStream<client::Msg>, SessionError> {
    let channel = match timeout(limit, session.channel_open_direct_streamlocal(remote_sock)).await {
        Err(_) => return Err(SessionError::Timeout("channel open")),
        Ok(Err(e)) => return Err(SessionError::Remote(format!("{remote_sock}: {e}"))),
        Ok(Ok(c)) => c,
    };
    Ok(channel.into_stream())
}

/// Swarm state as reported by the Docker daemon behind the tunnel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwarmInfo {
    /// Docker's `Swarm.LocalNodeState`: "inactive", "pending", "active", "error", "locked".
    pub local_node_state: String,
    /// Docker's `Swarm.ControlAvailable`: true only on manager nodes.
    pub control_available: bool,
    /// Docker's `Swarm.NodeID`, empty when not in a swarm.
    pub node_id: String,
    /// Docker's `ServerVersion`.
    pub server_version: String,
}

/// Result of one probe: how long the session took to open, and what the host reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub rtt: Duration,
    pub info: SwarmInfo,
}

/// Opens a session, reads `/info`, closes the session. The time to open is
/// the RTT signal used for node selection. No session is left open.
pub async fn probe(
    target: &Target,
    policy: HostKeyPolicy,
    settings: &Settings,
    remote_sock: &str,
) -> Result<Probe, SessionError> {
    let started = std::time::Instant::now();
    let sess = connect(target, policy, settings).await?;
    let rtt = started.elapsed();
    let info = docker_info(&sess, remote_sock, settings.channel_timeout).await;
    let _ = sess
        .disconnect(
            russh::Disconnect::ByApplication,
            "dockssh: probe done",
            "en",
        )
        .await;
    Ok(Probe { rtt, info: info? })
}

/// Fetches `GET /info` through the session and parses the Swarm fields.
pub async fn docker_info(
    session: &Session,
    remote_sock: &str,
    limit: Duration,
) -> Result<SwarmInfo, SessionError> {
    let mut stream = open_stream(session, remote_sock, limit).await?;
    stream
        .write_all(b"GET /info HTTP/1.1\r\nHost: docker\r\nConnection: close\r\n\r\n")
        .await
        .map_err(|e| SessionError::Remote(format!("write /info: {e}")))?;
    let mut raw = Vec::new();
    match timeout(limit, stream.read_to_end(&mut raw)).await {
        Err(_) => return Err(SessionError::Timeout("reading /info")),
        Ok(Err(e)) => return Err(SessionError::Remote(format!("read /info: {e}"))),
        Ok(Ok(_)) => {}
    }
    let body = http_body(&raw).map_err(SessionError::Remote)?;
    let json: Value = serde_json::from_slice(&body)
        .map_err(|e| SessionError::Remote(format!("/info is not JSON: {e}")))?;
    Ok(SwarmInfo {
        local_node_state: json["Swarm"]["LocalNodeState"]
            .as_str()
            .unwrap_or("inactive")
            .to_string(),
        control_available: json["Swarm"]["ControlAvailable"].as_bool().unwrap_or(false),
        node_id: json["Swarm"]["NodeID"].as_str().unwrap_or("").to_string(),
        server_version: json["ServerVersion"].as_str().unwrap_or("").to_string(),
    })
}

/// Returns the body of an HTTP/1.x 200 response, de-chunking if needed.
pub fn http_body(raw: &[u8]) -> Result<Vec<u8>, String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("no HTTP header terminator")?;
    let head = std::str::from_utf8(&raw[..split]).map_err(|_| "non-UTF-8 HTTP header")?;
    let body = &raw[split + 4..];
    let status_line = head.lines().next().unwrap_or("");
    if !status_line.contains(" 200 ") {
        return Err(format!("unexpected response: {status_line}"));
    }
    let chunked = head.lines().any(|l| {
        l.to_ascii_lowercase().starts_with("transfer-encoding:")
            && l.to_ascii_lowercase().contains("chunked")
    });
    if chunked {
        dechunk(body)
    } else {
        Ok(body.to_vec())
    }
}

fn dechunk(mut body: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line_end = body
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or("truncated chunk size line")?;
        let size_str = std::str::from_utf8(&body[..line_end]).map_err(|_| "bad chunk size")?;
        let size_str = size_str.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16).map_err(|_| "bad chunk size")?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if body.len() < size + 2 {
            return Err("truncated chunk".into());
        }
        out.extend_from_slice(&body[..size]);
        body = &body[size + 2..];
    }
}

/// Decides whether a target may join a tunnel, from its `/info` reply.
/// Swarm workers cannot serve cluster-wide operations, so they are refused.
pub fn swarm_role(info: &SwarmInfo) -> &'static str {
    match (info.local_node_state.as_str(), info.control_available) {
        ("active", true) => "manager",
        ("active", false) => "worker",
        _ => "standalone",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_file_must_be_private_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("id");
        std::fs::write(&key, b"x").unwrap();

        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(check_key_file(&key, own_uid()).is_ok());

        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o400)).unwrap();
        assert!(
            check_key_file(&key, own_uid()).is_ok(),
            "read-only owner is fine"
        );

        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            matches!(check_key_file(&key, own_uid()), Err(SessionError::KeyFile(m)) if m.contains("chmod 600"))
        );

        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o620)).unwrap();
        assert!(
            check_key_file(&key, own_uid()).is_err(),
            "group write is also refused"
        );
    }

    #[test]
    fn key_file_symlink_and_missing_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::write(&real, b"x").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(
            matches!(check_key_file(&link, own_uid()), Err(SessionError::KeyFile(m)) if m.contains("symlink"))
        );
        assert!(check_key_file(&dir.path().join("nope"), own_uid()).is_err());
        assert!(
            check_key_file(dir.path(), own_uid()).is_err(),
            "a directory is not a key"
        );
    }

    #[test]
    fn http_body_plain_and_chunked() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
        assert_eq!(http_body(plain).unwrap(), b"{}");

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6;ext=1\r\n world\r\n0\r\n\r\n";
        assert_eq!(http_body(chunked).unwrap(), b"hello world");
    }

    #[test]
    fn http_body_rejects_errors_and_truncation() {
        assert!(http_body(b"HTTP/1.1 500 Internal\r\n\r\nboom").is_err());
        assert!(http_body(b"HTTP/1.1 200 OK\r\n\r\nno terminator").is_ok());
        let cut = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n9\r\nshort";
        assert!(http_body(cut).is_err());
        assert!(http_body(b"garbage").is_err());
    }

    #[test]
    fn swarm_role_is_reported_for_every_kind_of_host() {
        let info = |state: &str, control: bool| SwarmInfo {
            local_node_state: state.into(),
            control_available: control,
            node_id: String::new(),
            server_version: String::new(),
        };
        assert_eq!(swarm_role(&info("active", true)), "manager");
        assert_eq!(swarm_role(&info("active", false)), "worker");
        assert_eq!(swarm_role(&info("inactive", false)), "standalone");
        assert_eq!(swarm_role(&info("", false)), "standalone");
    }
}

#[cfg(test)]
fn own_uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(std::env::temp_dir())
        .map(|m| m.uid())
        .unwrap_or(0)
}

#[cfg(test)]
mod owner_tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn a_key_owned_by_someone_else_is_refused_unless_the_caller_is_root() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("id");
        std::fs::write(&key, b"x").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();

        // The tunnel's owner is uid 4242, which does not own this file: refused.
        let err = check_key_file(&key, 4242).unwrap_err();
        assert!(matches!(err, SessionError::KeyFile(m) if m.contains("only the owner or root")));

        // Owner 0 means the tunnel was created by root, which may use any key.
        assert!(check_key_file(&key, 0).is_ok());
    }
}

#[cfg(test)]
mod read_key_tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn a_symlink_at_the_key_path_is_refused_when_read() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::write(&real, b"not a key").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        // O_NOFOLLOW makes the open itself fail, so the swap window is closed.
        assert!(matches!(read_key(&link, 0), Err(SessionError::KeyFile(_))));
    }

    #[test]
    fn a_key_read_checks_owner_on_the_open_file() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("id");
        std::fs::write(&key, b"not a key").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let err = read_key(&key, 4242).unwrap_err();
        assert!(matches!(err, SessionError::KeyFile(m) if m.contains("only the owner or root")));
    }
}

/// The tunnel owner's `~/.ssh/known_hosts`, found from /etc/passwd. Root maps to /root.
/// Set `DOCKSSH_OWNER_KNOWN_HOSTS=off` to ignore owner trust stores.
pub fn owner_known_hosts(owner_uid: u32) -> Option<PathBuf> {
    if std::env::var("DOCKSSH_OWNER_KNOWN_HOSTS")
        .map(|v| v == "off")
        .unwrap_or(false)
    {
        return None;
    }
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    let home = home_for_uid(&passwd, owner_uid)?;
    Some(PathBuf::from(home).join(".ssh").join("known_hosts"))
}

fn home_for_uid(passwd: &str, uid: u32) -> Option<String> {
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        (fields.len() >= 6 && fields[2].parse::<u32>().ok() == Some(uid))
            .then(|| fields[5].to_string())
    })
}

#[cfg(test)]
mod owner_store_tests {
    use super::*;

    #[test]
    fn home_is_found_by_uid() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\nalice:x:1000:1000::/home/alice:/bin/sh\n";
        assert_eq!(home_for_uid(passwd, 0).as_deref(), Some("/root"));
        assert_eq!(home_for_uid(passwd, 1000).as_deref(), Some("/home/alice"));
        assert_eq!(home_for_uid(passwd, 4242), None);
    }
}

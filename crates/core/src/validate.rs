use std::collections::HashSet;

use thiserror::Error;

use crate::record::TunnelRecord;

pub const MAX_NAME_LEN: usize = 63;
pub const MAX_TARGET_HOSTS: usize = 16;
pub const MIN_IDLE_TTL_SECS: u64 = 10;
pub const MAX_IDLE_TTL_SECS: u64 = 86_400;
pub const MAX_STREAMS_LIMIT: u32 = 1024;
pub const MAX_REMOTE_SOCK_LEN: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ValidationError {
    #[error("tunnel name must match ^[a-z0-9][a-z0-9-]{{0,62}}$, got {0:?}")]
    BadName(String),
    #[error("target_hosts must contain 1 to 16 entries, got {0}")]
    HostCount(usize),
    #[error("duplicate target host {0}:{1}")]
    DuplicateHost(String, u16),
    #[error("target host must not be empty")]
    EmptyHost,
    #[error("port must be 1..=65535")]
    BadPort,
    #[error("ssh user must not be empty")]
    EmptyUser,
    #[error("key path must be absolute")]
    KeyPathNotAbsolute,
    #[error(
        "remote socket path must be absolute, contain no '..' segment, and be at most 256 bytes"
    )]
    BadRemoteSock,
    #[error("{0} must not contain control characters, and host and user must not contain spaces or start with '-'")]
    BadText(&'static str),
    #[error("idle_ttl_secs must be 10..=86400, got {0}")]
    BadIdleTtl(u64),
    #[error("max_streams must be 1..=1024, got {0}")]
    BadMaxStreams(u32),
}

/// Tunnel names double as socket file names and Docker context names, so they
/// are restricted to a DNS-label-like form.
pub fn validate_name(name: &str) -> Result<(), ValidationError> {
    let valid = !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name.bytes().enumerate().all(|(i, b)| {
            let alnum = b.is_ascii_lowercase() || b.is_ascii_digit();
            if i == 0 {
                alnum
            } else {
                alnum || b == b'-'
            }
        });
    if valid {
        Ok(())
    } else {
        Err(ValidationError::BadName(name.to_string()))
    }
}

fn validate_remote_sock(path: &str) -> Result<(), ValidationError> {
    let ok = path.starts_with('/')
        && path.len() <= MAX_REMOTE_SOCK_LEN
        && !path.split('/').any(|seg| seg == "..");
    if ok {
        Ok(())
    } else {
        Err(ValidationError::BadRemoteSock)
    }
}

/// Host and user names reach logs and the SSH layer: no control characters, no
/// whitespace, and no leading '-'.
fn plain_word(s: &str) -> bool {
    !s.starts_with('-') && !s.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// Validates everything that can be checked without touching the filesystem
/// or the network. Key file permissions and reachability are checked later.
pub fn validate_record(r: &TunnelRecord) -> Result<(), ValidationError> {
    validate_name(&r.name)?;

    let n = r.target_hosts.len();
    if !(1..=MAX_TARGET_HOSTS).contains(&n) {
        return Err(ValidationError::HostCount(n));
    }
    let mut seen = HashSet::new();
    for t in &r.target_hosts {
        if t.host.trim().is_empty() {
            return Err(ValidationError::EmptyHost);
        }
        if t.port == 0 {
            return Err(ValidationError::BadPort);
        }
        if t.user.trim().is_empty() {
            return Err(ValidationError::EmptyUser);
        }
        if !plain_word(&t.host) {
            return Err(ValidationError::BadText("host"));
        }
        if !plain_word(&t.user) {
            return Err(ValidationError::BadText("user"));
        }
        if !t.key_path.starts_with('/') {
            return Err(ValidationError::KeyPathNotAbsolute);
        }
        if t.key_path.chars().any(char::is_control) {
            return Err(ValidationError::BadText("key path"));
        }
        if !seen.insert((t.host.clone(), t.port)) {
            return Err(ValidationError::DuplicateHost(t.host.clone(), t.port));
        }
    }

    validate_remote_sock(&r.remote_sock)?;

    if !(MIN_IDLE_TTL_SECS..=MAX_IDLE_TTL_SECS).contains(&r.idle_ttl_secs) {
        return Err(ValidationError::BadIdleTtl(r.idle_ttl_secs));
    }
    if !(1..=MAX_STREAMS_LIMIT).contains(&r.max_streams) {
        return Err(ValidationError::BadMaxStreams(r.max_streams));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{HostKeyPolicy, TargetHost};

    fn host(h: &str, port: u16) -> TargetHost {
        TargetHost {
            host: h.into(),
            port,
            user: "root".into(),
            key_path: "/etc/dockssh/id_ed25519".into(),
        }
    }

    fn record() -> TunnelRecord {
        TunnelRecord {
            name: "swarm-prod".into(),
            target_hosts: vec![host("10.0.0.1", 22)],
            remote_sock: "/var/run/docker.sock".into(),
            idle_ttl_secs: 600,
            max_streams: 64,
            host_key_policy: HostKeyPolicy::Strict,
            owner_uid: 0,
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn names_accept_valid_forms() {
        for n in ["a", "0", "ci-job-1", "a-b-c", &"a".repeat(63)] {
            assert!(validate_name(n).is_ok(), "{n} should be valid");
        }
    }

    #[test]
    fn names_reject_invalid_forms() {
        for n in [
            "",
            "-lead",
            "Upper",
            "under_score",
            "dot.name",
            "sp ace",
            "slash/x",
            "héllo",
            &"a".repeat(64),
        ] {
            assert!(validate_name(n).is_err(), "{n:?} should be invalid");
        }
    }

    #[test]
    fn host_count_bounds() {
        let mut r = record();
        r.target_hosts = vec![];
        assert_eq!(validate_record(&r), Err(ValidationError::HostCount(0)));

        r.target_hosts = (0..16).map(|i| host(&format!("h{i}"), 22)).collect();
        assert!(validate_record(&r).is_ok());

        r.target_hosts.push(host("h16", 22));
        assert_eq!(validate_record(&r), Err(ValidationError::HostCount(17)));
    }

    #[test]
    fn duplicate_hosts_rejected_but_same_host_other_port_allowed() {
        let mut r = record();
        r.target_hosts = vec![host("10.0.0.1", 22), host("10.0.0.1", 2222)];
        assert!(validate_record(&r).is_ok());

        r.target_hosts = vec![host("10.0.0.1", 22), host("10.0.0.1", 22)];
        assert_eq!(
            validate_record(&r),
            Err(ValidationError::DuplicateHost("10.0.0.1".into(), 22))
        );
    }

    #[test]
    fn host_user_and_key_path_reject_control_characters() {
        for (host, user, key) in [
            ("evil\nhost", "root", "/k"),
            ("-oProxyCommand=x", "root", "/k"),
            ("host name", "root", "/k"),
            ("host", "ro ot", "/k"),
            ("host", "root", "/k\nfake log line"),
        ] {
            let mut r = record();
            r.target_hosts = vec![TargetHost {
                host: host.into(),
                port: 22,
                user: user.into(),
                key_path: key.into(),
            }];
            assert!(
                matches!(validate_record(&r), Err(ValidationError::BadText(_))),
                "{host:?} {user:?} {key:?}"
            );
        }
        let mut ok = record();
        ok.target_hosts[0].key_path = "/home/a/my keys/id".into();
        assert!(
            validate_record(&ok).is_ok(),
            "spaces are fine in a key path"
        );
    }

    #[test]
    fn remote_sock_rules() {
        let mut r = record();
        for ok in ["/var/run/docker.sock", "/run/x/..y/docker.sock"] {
            r.remote_sock = ok.into();
            assert!(validate_record(&r).is_ok(), "{ok} should be valid");
        }
        for bad in ["var/run/docker.sock", "/var/../etc/passwd", "/..", ""] {
            r.remote_sock = bad.into();
            assert_eq!(
                validate_record(&r),
                Err(ValidationError::BadRemoteSock),
                "{bad}"
            );
        }
        r.remote_sock = format!("/{}", "a".repeat(256));
        assert_eq!(validate_record(&r), Err(ValidationError::BadRemoteSock));
    }

    #[test]
    fn ttl_and_stream_bounds() {
        let mut r = record();
        r.idle_ttl_secs = 9;
        assert_eq!(validate_record(&r), Err(ValidationError::BadIdleTtl(9)));
        r.idle_ttl_secs = 10;
        assert!(validate_record(&r).is_ok());
        r.idle_ttl_secs = 86_400;
        assert!(validate_record(&r).is_ok());
        r.idle_ttl_secs = 86_401;
        assert_eq!(
            validate_record(&r),
            Err(ValidationError::BadIdleTtl(86_401))
        );

        r.idle_ttl_secs = 600;
        r.max_streams = 0;
        assert_eq!(validate_record(&r), Err(ValidationError::BadMaxStreams(0)));
        r.max_streams = 1024;
        assert!(validate_record(&r).is_ok());
        r.max_streams = 1025;
        assert_eq!(
            validate_record(&r),
            Err(ValidationError::BadMaxStreams(1025))
        );
    }

    #[test]
    fn key_path_must_be_absolute_and_port_nonzero() {
        let mut r = record();
        r.target_hosts[0].key_path = "relative/key".into();
        assert_eq!(
            validate_record(&r),
            Err(ValidationError::KeyPathNotAbsolute)
        );
        r.target_hosts[0].key_path = "/k".into();
        r.target_hosts[0].port = 0;
        assert_eq!(validate_record(&r), Err(ValidationError::BadPort));
    }
}

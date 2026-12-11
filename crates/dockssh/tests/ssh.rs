//! Phase 3 tests that need a real SSH server and a real Docker socket.
//!
//! Enabled by environment variables. Without `DOCKSSH_TEST_SSH` every test
//! returns early and is reported as skipped.
//!
//!   DOCKSSH_TEST_SSH=user@host:port           target sshd (the build node uses root@127.0.0.1:22)
//!   DOCKSSH_TEST_KEY=/abs/path/to/key         private key, mode 0600, authorized for that user
//!   DOCKSSH_TEST_DOCKER_SOCK=/var/run/docker.sock   remote Docker socket (default shown)

use std::{
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_dockssh");

#[derive(Clone)]
struct EnvTarget {
    user: String,
    host: String,
    port: u16,
    key: PathBuf,
    docker_sock: String,
}

fn env_target() -> Option<EnvTarget> {
    let spec = std::env::var("DOCKSSH_TEST_SSH").ok()?;
    let key = PathBuf::from(std::env::var("DOCKSSH_TEST_KEY").ok()?);
    let docker_sock =
        std::env::var("DOCKSSH_TEST_DOCKER_SOCK").unwrap_or_else(|_| "/var/run/docker.sock".into());
    let (user, hostport) = spec.split_once('@')?;
    let (host, port) = hostport.rsplit_once(':')?;
    Some(EnvTarget {
        user: user.to_string(),
        host: host.to_string(),
        port: port.parse().ok()?,
        key,
        docker_sock,
    })
}

macro_rules! require_ssh {
    () => {
        match env_target() {
            Some(t) => t,
            None => {
                eprintln!("skipped: set DOCKSSH_TEST_SSH and DOCKSSH_TEST_KEY to run");
                return;
            }
        }
    };
}

struct Daemon {
    child: Child,
    run: PathBuf,
    state: PathBuf,
    log: PathBuf,
    _dir: TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn start() -> Daemon {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("run");
        let state = dir.path().join("state");
        let log = dir.path().join("daemon.log");
        let child = spawn_server(&run, &state, &log);
        wait_for_ctl(&run);
        Daemon {
            child,
            run,
            state,
            log,
            _dir: dir,
        }
    }

    fn cli(&self, args: &[&str]) -> Output {
        cli_in(&self.run, args)
    }

    fn socket(&self, name: &str) -> PathBuf {
        self.run.join("tunnels").join(format!("{name}.sock"))
    }

    fn known_hosts(&self) -> PathBuf {
        self.state.join("known_hosts")
    }

    fn log_text(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn state_of(&self, name: &str) -> String {
        let out = self.cli(&["inspect", name, "--json"]);
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
        v["state"].as_str().unwrap_or("?").to_string()
    }
}

fn spawn_server(run: &Path, state: &Path, log: &Path) -> Child {
    let err = std::fs::File::create(log).unwrap();
    Command::new(BIN)
        .arg("--server")
        .arg("--run-dir")
        .arg(run)
        .arg("--state-dir")
        .arg(state)
        .env("DOCKSSH_LOG", "info")
        .env("DOCKSSH_CONNECT_TIMEOUT", "5")
        .env("DOCKSSH_OWNER_KNOWN_HOSTS", "off")
        .env("DOCKSSH_CHANNEL_TIMEOUT", "5")
        .env("DOCKSSH_MAX_ROUNDS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(err)
        .spawn()
        .expect("spawn dockssh --server")
}

fn wait_for_ctl(run: &Path) {
    let sock = run.join("ctl.sock");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if UnixStream::connect(&sock).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("daemon did not open {}", sock.display());
}

fn cli_in(run: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .arg("--run-dir")
        .arg(run)
        .args(args)
        .output()
        .unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn code(out: &Output) -> i32 {
    out.status.code().unwrap_or(-1)
}

/// Writes the target's current host key into `known_hosts` using ssh-keyscan.
fn keyscan_into(path: &Path, host: &str, port: u16) {
    let out = Command::new("ssh-keyscan")
        .args(["-p", &port.to_string(), host])
        .output()
        .expect("ssh-keyscan");
    assert!(
        !out.stdout.is_empty(),
        "ssh-keyscan returned no key for {host}:{port}"
    );
    std::fs::write(path, out.stdout).unwrap();
}

/// Sends a plain HTTP GET over a tunnel socket and returns the raw reply.
fn http_get(sock: &Path, path: &str) -> std::io::Result<String> {
    let mut s = UnixStream::connect(sock)?;
    s.set_read_timeout(Some(Duration::from_secs(20)))?;
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: docker\r\nConnection: close\r\n\r\n"
    )?;
    let mut reply = String::new();
    s.read_to_string(&mut reply)?;
    Ok(reply)
}

fn create_args(name: &str, t: &EnvTarget, extra: &[&str]) -> Vec<String> {
    let mut v = vec![
        "create".to_string(),
        name.to_string(),
        "--host".to_string(),
        format!("{}:{}", t.host, t.port),
        "--user".to_string(),
        t.user.clone(),
        "--key".to_string(),
        t.key.display().to_string(),
        "--remote-sock".to_string(),
        t.docker_sock.clone(),
    ];
    v.extend(extra.iter().map(|s| s.to_string()));
    v
}

fn run_create(d: &Daemon, name: &str, t: &EnvTarget, extra: &[&str]) -> Output {
    let args = create_args(name, t, extra);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    d.cli(&refs)
}

// ------------------------------------------------------------------ tests

#[test]
fn wake_sleep_and_ping_through_real_sshd() {
    let t = require_ssh!();
    let d = Daemon::start();
    keyscan_into(&d.known_hosts(), &t.host, t.port);

    let out = run_create(&d, "live", &t, &[]);
    assert!(out.status.success(), "create: {}", stderr(&out));

    let out = d.cli(&["wake", "live"]);
    assert!(out.status.success(), "wake: {}", stderr(&out));
    assert_eq!(d.state_of("live"), "active");

    let reply = http_get(&d.socket("live"), "/_ping").unwrap();
    assert!(reply.starts_with("HTTP/1.1 200"), "ping reply: {reply}");
    assert!(reply.ends_with("OK"), "ping body: {reply}");

    let out = d.cli(&["sleep", "live"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(d.state_of("live"), "idle");
}

#[test]
fn hundred_concurrent_requests_share_one_ssh_handshake() {
    let t = require_ssh!();
    let d = Daemon::start();
    keyscan_into(&d.known_hosts(), &t.host, t.port);
    // 100 concurrent streams need headroom above the default max_streams of 64.
    assert!(run_create(&d, "mux", &t, &["--max-streams", "128"])
        .status
        .success());

    let sock = d.socket("mux");
    let handles: Vec<_> = (0..100)
        .map(|_| {
            let sock = sock.clone();
            thread::spawn(move || http_get(&sock, "/_ping"))
        })
        .collect();
    let ok = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(|r| r.as_ref().map(|s| s.ends_with("OK")).unwrap_or(false))
        .count();
    assert_eq!(ok, 100, "all 100 requests must succeed");

    let sessions = d.log_text().matches("ssh session established").count();
    assert_eq!(sessions, 1, "one SSH session for 100 streams");
}

#[test]
fn strict_policy_refuses_unknown_host_key() {
    let t = require_ssh!();
    let d = Daemon::start();
    std::fs::write(d.known_hosts(), b"").unwrap();

    let out = run_create(&d, "strict", &t, &["--host-key-policy", "strict"]);
    assert_eq!(code(&out), 1, "{}", stderr(&out));
    assert!(
        stderr(&out).contains("unknown host key"),
        "{}",
        stderr(&out)
    );
    assert!(d.cli(&["list", "--json"]).status.success());
    assert_eq!(stdout(&d.cli(&["list", "--json"])).trim(), "[]");
}

#[test]
fn accept_new_learns_the_key_then_strict_accepts_it() {
    let t = require_ssh!();
    let d = Daemon::start();
    std::fs::write(d.known_hosts(), b"").unwrap();

    let out = run_create(&d, "first", &t, &["--host-key-policy", "accept-new"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let learned = std::fs::read_to_string(d.known_hosts()).unwrap();
    assert!(
        learned.contains(&t.host),
        "known_hosts should now name the host"
    );

    let out = run_create(&d, "second", &t, &[]);
    assert!(
        out.status.success(),
        "strict must accept the learned key: {}",
        stderr(&out)
    );
}

#[test]
fn changed_host_key_is_refused() {
    let t = require_ssh!();
    let d = Daemon::start();
    // Record a different ed25519 key for the same host, so the real key looks changed.
    let other = d._dir_path().join("other");
    let status = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&other)
        .status()
        .expect("ssh-keygen");
    assert!(status.success());
    let pubkey = std::fs::read_to_string(other.with_extension("pub")).unwrap();
    let entry = if t.port == 22 {
        format!("{} {}", t.host, pubkey)
    } else {
        format!("[{}]:{} {}", t.host, t.port, pubkey)
    };
    std::fs::write(d.known_hosts(), entry).unwrap();

    let out = run_create(&d, "changed", &t, &[]);
    assert_eq!(code(&out), 1, "{}", stderr(&out));
    assert!(stderr(&out).contains("changed"), "{}", stderr(&out));
}

#[test]
fn world_readable_key_is_refused_at_create() {
    let t = require_ssh!();
    let d = Daemon::start();
    keyscan_into(&d.known_hosts(), &t.host, t.port);

    let loose = d._dir_path().join("loose_key");
    std::fs::copy(&t.key, &loose).unwrap();
    std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o644)).unwrap();
    let t2 = EnvTarget { key: loose, ..t };

    // Create checks the key before storing anything, even with --no-verify.
    let out = run_create(&d, "loose", &t2, &["--no-verify"]);
    assert_eq!(code(&out), 2, "{}", stderr(&out));
    assert!(stderr(&out).contains("chmod 600"), "{}", stderr(&out));
    assert!(d.cli(&["list", "--json"]).stdout.starts_with(b"[]"));
}

#[test]
fn key_not_in_authorized_keys_is_an_auth_failure() {
    let t = require_ssh!();
    let d = Daemon::start();
    keyscan_into(&d.known_hosts(), &t.host, t.port);

    let stranger = d._dir_path().join("stranger");
    let status = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&stranger)
        .status()
        .expect("ssh-keygen");
    assert!(status.success());
    std::fs::set_permissions(&stranger, std::fs::Permissions::from_mode(0o600)).unwrap();
    let t2 = EnvTarget { key: stranger, ..t };

    assert!(run_create(&d, "stranger", &t2, &["--no-verify"])
        .status
        .success());
    let out = d.cli(&["wake", "stranger"]);
    assert_eq!(code(&out), 5, "{}", stderr(&out));
    let detail: Value =
        serde_json::from_slice(&d.cli(&["inspect", "stranger", "--json"]).stdout).unwrap();
    assert!(detail["last_error"]
        .as_str()
        .unwrap()
        .contains("authentication"));
}

#[test]
fn missing_remote_socket_does_not_wedge_the_tunnel() {
    let t = require_ssh!();
    let d = Daemon::start();
    keyscan_into(&d.known_hosts(), &t.host, t.port);
    let bad = EnvTarget {
        docker_sock: "/nonexistent/dockssh-test.sock".into(),
        ..t.clone()
    };
    // Create would reject a socket it cannot read /info from, so skip verify to test wake.
    assert!(run_create(&d, "nosock", &bad, &["--no-verify"])
        .status
        .success());
    assert!(d.cli(&["wake", "nosock"]).status.success());

    // The channel open fails; the client sees the connection close with no reply.
    let reply = http_get(&d.socket("nosock"), "/_ping").unwrap_or_default();
    assert!(!reply.contains("200"), "no response expected: {reply}");
    // With no streams left the tunnel is Draining (idle timer running). The session is still up.
    let st = d.state_of("nosock");
    assert!(
        st == "active" || st == "draining",
        "session must survive a failed channel, got {st}"
    );

    // The same session still serves a good tunnel's traffic through a second tunnel.
    assert!(run_create(&d, "good", &t, &[]).status.success());
    assert!(d.cli(&["wake", "good"]).status.success());
    let reply = http_get(&d.socket("good"), "/_ping").unwrap();
    assert!(reply.ends_with("OK"), "{reply}");
}

#[test]
fn connect_timeout_is_enforced_for_unroutable_host() {
    let t = require_ssh!();
    let d = Daemon::start();
    let blackhole = EnvTarget {
        host: "10.255.255.1".into(),
        port: 22,
        ..t
    };
    assert!(run_create(&d, "blackhole", &blackhole, &["--no-verify"])
        .status
        .success());

    let started = Instant::now();
    let out = d.cli(&["wake", "blackhole"]);
    let took = started.elapsed();
    assert_eq!(code(&out), 5, "{}", stderr(&out));
    assert!(
        took < Duration::from_secs(15),
        "wake took {took:?}; the connect timeout did not apply"
    );
    let detail: Value =
        serde_json::from_slice(&d.cli(&["inspect", "blackhole", "--json"]).stdout).unwrap();
    let why = detail["last_error"].as_str().unwrap();
    assert!(
        why.contains("timed out") || why.contains("connect"),
        "{why}"
    );
}

#[test]
fn destroy_of_an_open_idle_session_needs_no_force() {
    let t = require_ssh!();
    let d = Daemon::start();
    keyscan_into(&d.known_hosts(), &t.host, t.port);
    assert!(run_create(&d, "busy", &t, &[]).status.success());
    assert!(d.cli(&["wake", "busy"]).status.success());
    // No streams are in flight, so destroy closes the session without --force.
    let out = d.cli(&["destroy", "busy"]);
    assert!(
        out.status.success(),
        "destroy with zero streams: {}",
        stderr(&out)
    );
}

#[test]
fn create_accepts_the_node_and_reports_its_swarm_role() {
    let t = require_ssh!();
    let d = Daemon::start();
    keyscan_into(&d.known_hosts(), &t.host, t.port);
    let out = run_create(&d, "role", &t, &[]);
    assert!(
        out.status.success(),
        "a non-swarm host must be accepted: {}",
        stderr(&out)
    );
    let v: Value = serde_json::from_slice(&d.cli(&["inspect", "role", "--json"]).stdout).unwrap();
    assert_eq!(v["hosts"][0]["swarm_role"], "standalone");
}

/// Keeps `Daemon` free of temp-dir bookkeeping in the tests above.
impl Daemon {
    fn _dir_path(&self) -> &Path {
        self._dir.path()
    }
}

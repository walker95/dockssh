//! Phase 2 integration tests. Each test starts a real `dockssh --server` in
//! its own temporary run and state directories and drives it with the CLI
//! or the raw control protocol.

use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;
use tempfile::TempDir;

/// A key file the daemon can open for the create checks: mode 0600, owned by the test user.
/// Tests never connect with it, so the contents do not matter.
fn test_key() -> String {
    use std::os::unix::fs::OpenOptionsExt;
    let path = std::env::temp_dir().join(format!("dockssh-test-key-{}", std::process::id()));
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        use std::io::Write;
        f.write_all(b"not a real key\n").unwrap();
    }
    path.display().to_string()
}

const BIN: &str = env!("CARGO_BIN_EXE_dockssh");

/// A running daemon, killed on drop.
struct Daemon {
    child: Child,
    run: PathBuf,
    state: PathBuf,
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
        let child = spawn_server(&run, &state);
        wait_for_ctl(&run);
        Daemon {
            child,
            run,
            state,
            _dir: dir,
        }
    }

    /// Stops the daemon process but keeps its directories, to test restart.
    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn restart(&mut self) {
        self.child = spawn_server(&self.run, &self.state);
        wait_for_ctl(&self.run);
    }

    fn cli(&self, args: &[&str]) -> Output {
        cli_in(&self.run, args)
    }

    fn socket(&self, name: &str) -> PathBuf {
        self.run.join("tunnels").join(format!("{name}.sock"))
    }

    fn create(&self, name: &str) {
        let out = self.create_raw(name);
        assert!(
            out.status.success(),
            "create {name} failed: {}",
            stderr(&out)
        );
    }

    fn create_raw(&self, name: &str) -> Output {
        self.cli(&[
            "create",
            name,
            "--host",
            "10.0.0.5",
            "--key",
            test_key().as_str(),
            "--no-verify",
        ])
    }

    fn list_json(&self) -> Vec<Value> {
        let out = self.cli(&["list", "--json"]);
        assert!(out.status.success(), "list failed: {}", stderr(&out));
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

fn spawn_server(run: &Path, state: &Path) -> Child {
    Command::new(BIN)
        .arg("--server")
        .arg("--run-dir")
        .arg(run)
        .arg("--state-dir")
        .arg(state)
        .env("DOCKSSH_LOG", "info")
        .env("DOCKSSH_CONNECT_TIMEOUT", "1")
        .env("DOCKSSH_OWNER_KNOWN_HOSTS", "off")
        .env("DOCKSSH_CHANNEL_TIMEOUT", "1")
        .env("DOCKSSH_MAX_ROUNDS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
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
        .expect("run dockssh")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn code(out: &Output) -> i32 {
    out.status.code().unwrap_or(-1)
}

/// Sends a raw line to ctl.sock and returns the parsed reply.
fn raw_request(run: &Path, line: &str) -> Value {
    let mut s = UnixStream::connect(run.join("ctl.sock")).unwrap();
    s.write_all(line.as_bytes()).unwrap();
    s.write_all(b"\n").unwrap();
    let mut reply = String::new();
    BufReader::new(s).read_line(&mut reply).unwrap();
    serde_json::from_str(&reply).unwrap()
}

// ---------------------------------------------------------------- lifecycle

#[test]
fn create_list_wake_sleep_destroy() {
    let d = Daemon::start();
    d.create("ci");

    let list = d.list_json();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["name"], "ci");
    assert_eq!(list[0]["state"], "idle");
    assert_eq!(list[0]["hosts"], 1);

    let mode = std::fs::metadata(d.socket("ci"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "tunnel socket must be 0600");

    // No SSH target is reachable in this test. Wake must fail cleanly: exit 5, state failed.
    let out = d.cli(&["wake", "ci"]);
    assert_eq!(code(&out), 5, "{}", stderr(&out));
    assert_eq!(d.list_json()[0]["state"], "failed");

    let out = d.cli(&["sleep", "ci"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(d.list_json()[0]["state"], "idle");

    let out = d.cli(&["destroy", "ci"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        !d.socket("ci").exists(),
        "socket must be removed on destroy"
    );
    assert!(d.list_json().is_empty());
}

#[test]
fn print_uri_outputs_only_the_uri() {
    let d = Daemon::start();
    let out = d.cli(&[
        "create",
        "ci",
        "--host",
        "10.0.0.5",
        "--key",
        test_key().as_str(),
        "--no-verify",
        "--print-uri",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout.trim(),
        format!("unix://{}", d.socket("ci").display())
    );
}

#[test]
fn inspect_json_contains_record_and_runtime_fields() {
    let d = Daemon::start();
    d.create("ci");
    let out = d.cli(&["inspect", "ci", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["record"]["name"], "ci");
    assert_eq!(v["record"]["idle_ttl_secs"], 600);
    assert_eq!(v["record"]["max_streams"], 64);
    assert_eq!(v["record"]["host_key_policy"], "accept-new");
    assert_eq!(v["record"]["target_hosts"][0]["host"], "10.0.0.5");
    assert_eq!(v["state"], "idle");
    assert_eq!(v["active_streams"], 0);
}

#[test]
fn client_is_refused_with_503_when_target_unreachable() {
    let d = Daemon::start();
    d.create("ci");
    let mut s = UnixStream::connect(d.socket("ci")).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut reply = String::new();
    s.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 503"), "{reply}");
    assert!(reply.contains("no ssh session"), "{reply}");
}

// ----------------------------------------------------------------- recovery

#[test]
fn records_and_sockets_survive_restart() {
    let mut d = Daemon::start();
    d.create("alpha");
    d.create("beta");

    d.stop();
    assert!(
        d.socket("alpha").exists(),
        "socket file remains after daemon stops"
    );
    d.restart();

    let list = d.list_json();
    let names: Vec<&str> = list.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["alpha", "beta"]);
    assert!(
        list.iter().all(|t| t["state"] == "idle"),
        "all restored tunnels start Idle"
    );

    // Wake cannot succeed without a reachable SSH target: exit 5.
    let out = d.cli(&["wake", "alpha"]);
    assert_eq!(code(&out), 5, "{}", stderr(&out));
}

#[test]
fn bad_socket_at_startup_marks_only_that_tunnel_failed() {
    let mut d = Daemon::start();
    d.create("good");
    d.create("bad");
    d.stop();

    // Something else now occupies the bad tunnel's path.
    std::fs::remove_file(d.socket("bad")).unwrap();
    std::fs::write(d.socket("bad"), b"not a socket").unwrap();

    d.restart();
    let list = d.list_json();
    let bad = list.iter().find(|t| t["name"] == "bad").unwrap();
    let good = list.iter().find(|t| t["name"] == "good").unwrap();
    assert_eq!(bad["state"], "failed");
    assert_eq!(good["state"], "idle");

    let detail = d.cli(&["inspect", "bad", "--json"]);
    let v: Value = serde_json::from_slice(&detail.stdout).unwrap();
    assert!(v["last_error"].as_str().unwrap().contains("not a socket"));
    assert!(
        d.socket("bad").exists(),
        "the foreign file must not be deleted"
    );
}

// ------------------------------------------------------------ socket safety

#[test]
fn stale_socket_is_replaced() {
    let d = Daemon::start();
    let path = d.socket("ci");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap()); // leaves a stale socket file
    assert!(path.exists());

    let out = d.create_raw("ci");
    assert!(
        out.status.success(),
        "stale socket should be replaced: {}",
        stderr(&out)
    );
}

#[test]
fn live_socket_blocks_create() {
    let d = Daemon::start();
    let path = d.socket("ci");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let _live = std::os::unix::net::UnixListener::bind(&path).unwrap();

    let out = d.create_raw("ci");
    assert_eq!(code(&out), 1);
    assert!(stderr(&out).contains("in use"), "{}", stderr(&out));
    assert!(path.exists(), "a live socket must not be removed");
}

#[test]
fn regular_file_at_socket_path_blocks_create_and_is_kept() {
    let d = Daemon::start();
    let path = d.socket("ci");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"precious").unwrap();

    let out = d.create_raw("ci");
    assert_eq!(code(&out), 1);
    assert!(stderr(&out).contains("not a socket"));
    assert_eq!(std::fs::read(&path).unwrap(), b"precious");
}

#[test]
fn symlink_at_socket_path_is_refused_and_not_followed() {
    let d = Daemon::start();
    let path = d.socket("ci");
    let target = d._dir.path().join("victim");
    std::fs::write(&target, b"do not touch").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();

    let out = d.create_raw("ci");
    assert_eq!(code(&out), 1);
    assert!(stderr(&out).contains("symlink"));
    assert_eq!(std::fs::read(&target).unwrap(), b"do not touch");
}

// ----------------------------------------------------------- input and state

#[test]
fn invalid_name_is_exit_2_and_creates_nothing() {
    let d = Daemon::start();
    let out = d.create_raw("Bad_Name");
    assert_eq!(code(&out), 2, "{}", stderr(&out));
    assert!(d.list_json().is_empty());
}

#[test]
fn duplicate_name_is_rejected() {
    let d = Daemon::start();
    d.create("ci");
    let out = d.create_raw("ci");
    assert_eq!(code(&out), 1);
    assert!(stderr(&out).contains("already exists"));
    assert_eq!(d.list_json().len(), 1);
}

#[test]
fn unknown_tunnel_is_not_found() {
    let d = Daemon::start();
    assert_eq!(code(&d.cli(&["inspect", "nope"])), 1);
    assert_eq!(code(&d.cli(&["wake", "nope"])), 1);
    assert_eq!(code(&d.cli(&["destroy", "nope"])), 1);
}

#[test]
fn concurrent_creates_with_distinct_names_all_succeed() {
    let d = Daemon::start();
    let run = d.run.clone();
    let handles: Vec<_> = (0..50)
        .map(|i| {
            let run = run.clone();
            thread::spawn(move || {
                cli_in(
                    &run,
                    &[
                        "create",
                        &format!("t{i:02}"),
                        "--host",
                        "10.0.0.5",
                        "--key",
                        test_key().as_str(),
                        "--no-verify",
                    ],
                )
            })
        })
        .collect();
    let ok = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(|o| o.status.success())
        .count();
    assert_eq!(ok, 50);
    assert_eq!(d.list_json().len(), 50);
}

#[test]
fn concurrent_creates_with_same_name_yield_exactly_one_winner() {
    let d = Daemon::start();
    let run = d.run.clone();
    let handles: Vec<_> = (0..20)
        .map(|_| {
            let run = run.clone();
            thread::spawn(move || {
                cli_in(
                    &run,
                    &[
                        "create",
                        "same",
                        "--host",
                        "10.0.0.5",
                        "--key",
                        test_key().as_str(),
                        "--no-verify",
                    ],
                )
            })
        })
        .collect();
    let ok = handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .filter(|o| o.status.success())
        .count();
    assert_eq!(ok, 1);
    assert_eq!(d.list_json().len(), 1);
}

#[test]
fn protocol_version_mismatch_is_rejected() {
    let d = Daemon::start();
    let reply = raw_request(&d.run, r#"{"version":2,"op":"list"}"#);
    assert_eq!(reply["status"], "err");
    assert_eq!(reply["code"], "unsupported_version");
}

#[test]
fn malformed_request_gets_structured_error_and_daemon_survives() {
    let d = Daemon::start();
    let reply = raw_request(&d.run, "this is not json");
    assert_eq!(reply["status"], "err");
    assert_eq!(reply["code"], "invalid_input");
    assert!(
        d.list_json().is_empty(),
        "daemon still answers after bad input"
    );
}

// -------------------------------------------------------------------- prune

#[test]
fn prune_removes_tunnels_whose_socket_is_gone() {
    let d = Daemon::start();
    d.create("gone");
    d.create("kept");
    std::fs::remove_file(d.socket("gone")).unwrap();

    let out = d.cli(&["prune", "--dry-run"]);
    assert!(stdout_of(&out).contains("would remove gone"));
    assert_eq!(d.list_json().len(), 2, "dry run deletes nothing");

    let out = d.cli(&["prune"]);
    assert!(stdout_of(&out).contains("removed gone"));
    let names: Vec<String> = d
        .list_json()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, ["kept"]);
}

#[test]
fn wake_to_unreachable_target_reports_reason() {
    let d = Daemon::start();
    d.create("ci");
    let out = d.cli(&["wake", "ci"]);
    assert_eq!(code(&out), 5);
    let detail = d.cli(&["inspect", "ci", "--json"]);
    let v: Value = serde_json::from_slice(&detail.stdout).unwrap();
    assert_eq!(v["state"], "failed");
    assert!(
        v["last_error"].as_str().unwrap().contains("10.0.0.5"),
        "reason should name the target: {}",
        v["last_error"]
    );
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

// ------------------------------------------------------------ docker context

/// Writes a fake `docker` that logs its arguments and behaves per env vars.
fn fake_docker(dir: &Path) -> PathBuf {
    let log = dir.join("docker.log");
    let script = dir.join("docker");
    std::fs::write(
        &script,
        format!(
            r#"#!/bin/sh
echo "$@" >> "{log}"
case "$1 $2" in
  "context create") if [ -n "$FAKE_CREATE_FAIL" ]; then echo "boom" >&2; exit 1; fi; exit 0 ;;
  "context inspect") if [ -n "$FAKE_CTX_HOST" ]; then echo "$FAKE_CTX_HOST"; exit 0; fi; exit 1 ;;
  "context rm") exit 0 ;;
esac
exit 0
"#,
            log = log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn docker_log(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("docker.log")).unwrap_or_default()
}

#[test]
fn create_with_context_registers_docker_context() {
    let d = Daemon::start();
    let bin = fake_docker(d._dir.path());
    let out = Command::new(BIN)
        .arg("--run-dir")
        .arg(&d.run)
        .env("DOCKSSH_DOCKER_BIN", &bin)
        .args([
            "create",
            "ci",
            "--host",
            "10.0.0.5",
            "--key",
            test_key().as_str(),
            "--no-verify",
            "--context",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let expected_host = format!("host=unix://{}", d.socket("ci").display());
    assert!(
        docker_log(d._dir.path()).contains(&format!("context create ci --docker {expected_host}")),
        "log was: {}",
        docker_log(d._dir.path())
    );
}

#[test]
fn failed_docker_context_create_rolls_the_tunnel_back() {
    let d = Daemon::start();
    let bin = fake_docker(d._dir.path());
    let out = Command::new(BIN)
        .arg("--run-dir")
        .arg(&d.run)
        .env("DOCKSSH_DOCKER_BIN", &bin)
        .env("FAKE_CREATE_FAIL", "1")
        .args([
            "create",
            "ci",
            "--host",
            "10.0.0.5",
            "--key",
            test_key().as_str(),
            "--no-verify",
            "--context",
        ])
        .output()
        .unwrap();
    assert_eq!(code(&out), 1);
    assert!(stderr(&out).contains("rolled back"));
    assert!(d.list_json().is_empty(), "no half-made tunnel may remain");
    assert!(!d.socket("ci").exists());
}

#[test]
fn destroy_removes_only_a_context_that_points_at_the_tunnel() {
    let d = Daemon::start();
    let bin = fake_docker(d._dir.path());
    d.create("ci");

    // Context points elsewhere: it must be left alone.
    let out = Command::new(BIN)
        .arg("--run-dir")
        .arg(&d.run)
        .env("DOCKSSH_DOCKER_BIN", &bin)
        .env("FAKE_CTX_HOST", "unix:///var/run/docker.sock")
        .args(["destroy", "ci"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!docker_log(d._dir.path()).contains("context rm"));

    // Context points at this tunnel: it is removed.
    d.create("ci");
    let uri = format!("unix://{}", d.socket("ci").display());
    let out = Command::new(BIN)
        .arg("--run-dir")
        .arg(&d.run)
        .env("DOCKSSH_DOCKER_BIN", &bin)
        .env("FAKE_CTX_HOST", &uri)
        .args(["destroy", "ci"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(docker_log(d._dir.path()).contains("context rm -f ci"));
}

// ---------------------------------------------------- binary modes and help

#[test]
fn server_mode_rejects_a_subcommand() {
    let d = Daemon::start();
    let out = Command::new(BIN)
        .args(["--server", "--run-dir"])
        .arg(&d.run)
        .arg("list")
        .output()
        .unwrap();
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("takes no subcommand"));
}

#[test]
fn version_flag_works_without_a_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(BIN)
        .arg("--run-dir")
        .arg(dir.path().join("nothing"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(stdout_of(&out).starts_with("dockssh "));
}

#[test]
fn cli_without_daemon_exits_3() {
    let dir = tempfile::tempdir().unwrap();
    let out = cli_in(&dir.path().join("nothing"), &["list"]);
    assert_eq!(code(&out), 3);
    assert!(stderr(&out).contains("cannot reach"));
}

#[test]
fn subcommand_help_shows_examples() {
    let out = Command::new(BIN)
        .args(["create", "--help"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(stdout_of(&out).contains("Examples:"));
}

#[test]
fn bash_completions_cover_subcommands() {
    let out = Command::new(BIN)
        .args(["completions", "bash"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let script = stdout_of(&out);
    assert!(script.contains("dockssh"));
    for sub in [
        "create", "destroy", "list", "inspect", "prune", "wake", "sleep",
    ] {
        assert!(script.contains(sub), "completion script misses {sub}");
    }
}

#[test]
fn db_get_and_list_return_stored_records() {
    let d = Daemon::start();
    d.create("ci");
    let out = d.cli(&["db", "get", "ci"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["name"], "ci");

    let out = d.cli(&["db", "list"]);
    let arr: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(arr.as_array().unwrap().len(), 1);

    assert_eq!(code(&d.cli(&["db", "get", "missing"])), 1);
}

// ---------------------------------------------------- hostile control input

/// Random and oversized input on ctl.sock must never crash the daemon or
/// leave it unable to answer a valid request.
#[test]
fn control_socket_survives_hostile_input() {
    use std::io::Write as _;
    let d = Daemon::start();

    // Deterministic pseudo-random garbage (xorshift), including newlines and NULs.
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..300 {
        let len = (next() % 512) as usize;
        let bytes: Vec<u8> = (0..len).map(|_| next() as u8).collect();
        if let Ok(mut s) = UnixStream::connect(d.run.join("ctl.sock")) {
            s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            s.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
            let _ = s.write_all(&bytes);
            let _ = s.write_all(b"\n");
            let mut sink = Vec::new();
            let _ = s.read_to_end(&mut sink);
        }
    }

    // A request far larger than the limit, with no newline.
    if let Ok(mut s) = UnixStream::connect(d.run.join("ctl.sock")) {
        s.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
        let _ = s.write_all(&vec![b'a'; 256 * 1024]);
        let mut sink = Vec::new();
        // macOS rejects a timeout change on a socket the daemon already closed. The read below still returns.
        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = s.read_to_end(&mut sink);
    }

    // The daemon still answers a valid request.
    assert!(
        d.list_json().is_empty(),
        "daemon must still serve list after hostile input"
    );
    d.create("after");
    assert_eq!(d.list_json().len(), 1);
}

#[test]
fn db_repair_on_a_clean_database_reports_nothing() {
    // `db repair` is root only. Run it as root; skip for other users.
    let uid = std::process::Command::new("id").arg("-u").output().unwrap();
    if String::from_utf8_lossy(&uid.stdout).trim() != "0" {
        eprintln!("skipped: needs root");
        return;
    }
    let d = Daemon::start();
    d.create("ci");
    let out = d.cli(&["db", "repair"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["checked"], 1);
    assert_eq!(v["findings"].as_array().unwrap().len(), 0);
    assert_eq!(v["applied"], false);
    assert!(v["backup"].is_null(), "dry run writes no backup");
}

#[test]
fn unknown_log_level_is_a_usage_error() {
    let out = Command::new(BIN)
        .args([
            "--log-level",
            "verbose",
            "--run-dir",
            "/nonexistent",
            "list",
        ])
        .output()
        .unwrap();
    assert_eq!(code(&out), 2, "{}", stderr(&out));
    assert!(
        stderr(&out).contains("notice"),
        "the error should list the valid levels"
    );
}

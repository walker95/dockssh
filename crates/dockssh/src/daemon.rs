//! The daemon: owns the state database, one Unix listener per tunnel, and the
//! control socket that the CLI talks to.

use std::{
    collections::HashMap,
    io,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use dockssh_core::{
    protocol::{ErrorCode, Op, Request, Response, TunnelSummary, PROTOCOL_VERSION},
    state::TunnelState,
    validate_record, TunnelRecord,
};
use russh::Disconnect;
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{Mutex, Semaphore},
    task::JoinHandle,
    time::timeout,
};
use tracing::{debug, info, warn};

use crate::log::notice;
use crate::{
    session::{self, Settings, Target},
    store::Store,
    tunnel::{self, Knobs, Shared},
};

/// Longest request line accepted on `ctl.sock`.
const MAX_REQUEST_BYTES: u64 = 64 * 1024;
/// How long a client has to send its request line on `ctl.sock`.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Control connections served at once. More are closed at once, so idle clients
/// cannot use up the daemon's file descriptors.
const MAX_CONTROL_CONNECTIONS: usize = 128;
/// Tunnels one non-root user may own, and tunnels in total.
const MAX_TUNNELS_PER_USER: usize = 256;
const MAX_TUNNELS: usize = 4096;

#[derive(Debug, Clone)]
pub struct Config {
    pub run_dir: PathBuf,
    pub state_dir: PathBuf,
    pub known_hosts: PathBuf,
    pub connect_timeout: Duration,
    pub channel_timeout: Duration,
    pub knobs: Knobs,
}

/// How long SIGTERM waits for in-flight streams before closing sessions.
const DRAIN_LIMIT: Duration = Duration::from_secs(30);

struct Tunnel {
    shared: Arc<Shared>,
    socket_path: PathBuf,
    accept_task: Option<JoinHandle<()>>,
    supervisor_task: Option<JoinHandle<()>>,
}

impl Tunnel {
    fn stop_tasks(&mut self) {
        if let Some(t) = self.accept_task.take() {
            t.abort();
        }
        if let Some(t) = self.supervisor_task.take() {
            t.abort();
        }
    }
}

struct Inner {
    store: Store,
    tunnels: HashMap<String, Tunnel>,
}

pub struct Daemon {
    cfg: Config,
    inner: Mutex<Inner>,
    /// Bound before any tunnel is restored, so the daemon stays reachable even when
    /// restoring runs out of resources. Taken by `serve`.
    control: std::sync::Mutex<Option<UnixListener>>,
    control_slots: Arc<Semaphore>,
}

type OpResult = Result<serde_json::Value, (ErrorCode, String)>;

fn fail(code: ErrorCode, msg: impl Into<String>) -> (ErrorCode, String) {
    (code, msg.into())
}

fn internal(e: impl std::fmt::Display) -> (ErrorCode, String) {
    fail(ErrorCode::Internal, e.to_string())
}

#[derive(Debug)]
enum SocketError {
    Conflict(String),
    Io(io::Error),
}

impl std::fmt::Display for SocketError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SocketError::Conflict(m) => f.write_str(m),
            SocketError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<SocketError> for (ErrorCode, String) {
    fn from(e: SocketError) -> Self {
        match e {
            SocketError::Conflict(m) => fail(ErrorCode::Conflict, m),
            SocketError::Io(e) => internal(e),
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Makes `path` ready for a new listener. A stale socket (nothing listening)
/// is removed. A live socket, a symlink, or any other file is an error, and
/// is never removed or followed.
fn prepare_socket_path(path: &Path) -> Result<(), SocketError> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(SocketError::Io(e)),
        Ok(md) => {
            let ft = md.file_type();
            if ft.is_symlink() {
                return Err(SocketError::Conflict(format!(
                    "{} is a symlink; refusing to touch it",
                    path.display()
                )));
            }
            if !ft.is_socket() {
                return Err(SocketError::Conflict(format!(
                    "{} exists and is not a socket",
                    path.display()
                )));
            }
            match std::os::unix::net::UnixStream::connect(path) {
                Ok(_) => Err(SocketError::Conflict(format!(
                    "{} is in use by a live listener",
                    path.display()
                ))),
                Err(_) => std::fs::remove_file(path).map_err(SocketError::Io),
            }
        }
    }
}

/// Removes a socket that this daemon created, if it is still a socket.
fn remove_own_socket(path: &Path) {
    if let Ok(md) = std::fs::symlink_metadata(path) {
        if md.file_type().is_socket() {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Daemon {
    pub async fn start(cfg: Config) -> Result<Arc<Daemon>> {
        std::fs::create_dir_all(cfg.run_dir.join("tunnels"))
            .with_context(|| format!("creating {}", cfg.run_dir.display()))?;
        // Every local user must reach ctl.sock, so the run directory is traversable by all.
        std::fs::set_permissions(&cfg.run_dir, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("setting mode on {}", cfg.run_dir.display()))?;
        let store = Store::open(&cfg.state_dir.join("tunnels.redb"))?;
        let tunnels_dir = cfg.run_dir.join("tunnels");
        std::fs::set_permissions(&tunnels_dir, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("setting mode on {}", tunnels_dir.display()))?;

        let path = cfg.run_dir.join("ctl.sock");
        prepare_socket_path(&path).map_err(|e| match e {
            SocketError::Conflict(m) => anyhow::anyhow!("{m} (is another daemon running?)"),
            SocketError::Io(e) => e.into(),
        })?;
        let control =
            UnixListener::bind(&path).with_context(|| format!("binding {}", path.display()))?;
        // Open to every local user: the daemon's owner checks decide what each user may change.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))?;

        let daemon = Arc::new(Daemon {
            cfg,
            inner: Mutex::new(Inner {
                store,
                tunnels: HashMap::new(),
            }),
            control: std::sync::Mutex::new(Some(control)),
            control_slots: Arc::new(Semaphore::new(MAX_CONTROL_CONNECTIONS)),
        });

        // Startup recovery: every stored tunnel comes back in Idle, or in
        // Failed if its socket cannot be bound. The daemon keeps running.
        let mut inner = daemon.inner.lock().await;
        let (records, corrupt) = inner.store.list()?;
        for key in corrupt {
            warn!(key = %key, "skipping unreadable stored record; `dockssh db repair` can remove it");
        }
        for rec in records {
            let name = rec.name.clone();
            let socket_path = daemon.socket_path(&name);
            let tunnel = match daemon.bind_tunnel_socket(&socket_path, rec.owner_uid) {
                Ok(listener) => {
                    info!(tunnel = %name, "restored");
                    let shared = daemon.new_shared(rec, TunnelState::Idle);
                    let accept = tunnel::spawn_accept_loop(listener, Arc::clone(&shared));
                    let supervisor = tunnel::spawn_supervisor(Arc::clone(&shared));
                    Tunnel {
                        shared,
                        socket_path,
                        accept_task: Some(accept),
                        supervisor_task: Some(supervisor),
                    }
                }
                Err(e) => {
                    notice!(tunnel = %name, error = %e, "tunnel restored in failed state");
                    let shared = daemon.new_shared(rec, TunnelState::Failed);
                    shared.set_failed_reason(Some(e.to_string()));
                    Tunnel {
                        shared,
                        socket_path,
                        accept_task: None,
                        supervisor_task: None,
                    }
                }
            };
            inner.tunnels.insert(name, tunnel);
        }
        drop(inner);
        Ok(daemon)
    }

    fn settings(&self) -> Settings {
        Settings {
            known_hosts: self.cfg.known_hosts.clone(),
            connect_timeout: self.cfg.connect_timeout,
            channel_timeout: self.cfg.channel_timeout,
        }
    }

    fn new_shared(&self, record: TunnelRecord, initial: TunnelState) -> Arc<Shared> {
        Shared::new(record, self.settings(), self.cfg.knobs.clone(), initial)
    }

    fn socket_path(&self, name: &str) -> PathBuf {
        self.cfg
            .run_dir
            .join("tunnels")
            .join(format!("{name}.sock"))
    }

    /// Creates the listener for one tunnel: stale-socket cleanup, bind, then
    /// ownership by the tunnel's owner and mode `0600`. Only the owner may use the
    /// tunnel, because it is a route to a remote Docker daemon.
    fn bind_tunnel_socket(&self, path: &Path, owner_uid: u32) -> Result<UnixListener, SocketError> {
        prepare_socket_path(path)?;
        let listener = UnixListener::bind(path).map_err(SocketError::Io)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(SocketError::Io)?;
        std::os::unix::fs::chown(path, Some(owner_uid), None).map_err(SocketError::Io)?;
        Ok(listener)
    }

    /// Serves the control socket until SIGTERM. On SIGTERM it stops accepting,
    /// waits up to `DRAIN_LIMIT` for in-flight streams, then closes every session.
    pub async fn serve(self: Arc<Self>) -> Result<()> {
        use tokio::signal::unix::{signal, SignalKind};

        let path = self.cfg.run_dir.join("ctl.sock");
        let listener = self
            .control
            .lock()
            .unwrap()
            .take()
            .context("serve called twice")?;
        notice!(version = env!("CARGO_PKG_VERSION"), pid = std::process::id(), uid = current_uid(), socket = %path.display(), "dockssh daemon started");

        let mut term = signal(SignalKind::terminate())?;
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let stream = match accepted {
                        Ok((stream, _)) => stream,
                        // For example out of file descriptors. Not fatal: wait and go on.
                        Err(e) => {
                            warn!(error = %e, "control accept failed");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            continue;
                        }
                    };
                    // At the limit the connection is dropped, and the client sees it closed.
                    let Ok(slot) = Arc::clone(&self.control_slots).try_acquire_owned() else {
                        continue;
                    };
                    let daemon = Arc::clone(&self);
                    tokio::spawn(async move {
                        if let Err(e) = daemon.handle_conn(stream).await {
                            warn!(error = %e, "control connection failed");
                        }
                        drop(slot);
                    });
                }
                _ = term.recv() => {
                    notice!("SIGTERM received: draining in-flight streams");
                    break;
                }
            }
        }
        drop(listener);
        self.drain().await;
        let _ = std::fs::remove_file(&path);
        notice!("shutdown complete");
        Ok(())
    }

    async fn drain(&self) {
        let deadline = tokio::time::Instant::now() + DRAIN_LIMIT;
        loop {
            let (busy, shareds): (u32, Vec<Arc<Shared>>) = {
                let inner = self.inner.lock().await;
                let shareds: Vec<Arc<Shared>> = inner
                    .tunnels
                    .values()
                    .map(|t| Arc::clone(&t.shared))
                    .collect();
                (shareds.iter().map(|s| s.active_streams()).sum(), shareds)
            };
            if busy == 0 {
                for s in &shareds {
                    s.close_session().await;
                }
                return;
            }
            if tokio::time::Instant::now() >= deadline {
                warn!(streams = busy, "drain limit reached; closing sessions");
                for s in &shareds {
                    s.close_session().await;
                }
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn handle_conn(&self, stream: UnixStream) -> Result<()> {
        let cred = stream.peer_cred()?;

        let (read_half, mut write_half) = stream.into_split();
        let mut lines = BufReader::new(read_half.take(MAX_REQUEST_BYTES)).lines();
        let line = match timeout(REQUEST_TIMEOUT, lines.next_line()).await {
            Ok(line) => line?,
            Err(_) => return Ok(()),
        };
        let response = match line {
            None => return Ok(()),
            Some(line) => match serde_json::from_str::<Request>(&line) {
                Err(e) => Response::err(ErrorCode::InvalidInput, format!("bad request: {e}")),
                Ok(req) if req.version != PROTOCOL_VERSION => Response::err(
                    ErrorCode::UnsupportedVersion,
                    format!(
                        "protocol version {} not supported; daemon speaks {PROTOCOL_VERSION}",
                        req.version
                    ),
                ),
                Ok(req) => self.handle(req.op, cred.uid()).await,
            },
        };

        let mut out = serde_json::to_vec(&response)?;
        out.push(b'\n');
        write_half.write_all(&out).await?;
        write_half.shutdown().await?;
        Ok(())
    }

    pub async fn handle(&self, op: Op, caller_uid: u32) -> Response {
        let op_name = match &op {
            Op::Create { .. } => "create",
            Op::Metrics => "metrics",
            Op::Destroy { .. } => "destroy",
            Op::List => "list",
            Op::Inspect { .. } => "inspect",
            Op::Prune { .. } => "prune",
            Op::Wake { .. } => "wake",
            Op::Sleep { .. } => "sleep",
            Op::DbGet { .. } => "db_get",
            Op::DbList => "db_list",
            Op::DbRepair { .. } => "db_repair",
        };
        let started = std::time::Instant::now();
        debug!(op = op_name, caller_uid, "control request");
        let result = match op {
            Op::Create { record, verify } => self.create(record, verify, caller_uid).await,
            Op::Destroy { name, force } => self.destroy(&name, force, caller_uid).await,
            Op::List => self.list().await,
            Op::Inspect { name } => self.inspect(&name).await,
            Op::Prune { dry_run } => self.prune(dry_run, caller_uid).await,
            Op::Wake { name } => self.wake(&name, caller_uid).await,
            Op::Sleep { name } => self.sleep(&name, caller_uid).await,
            Op::DbGet { name } => self.db_get(&name).await,
            Op::DbList => self.db_list().await,
            Op::DbRepair { apply } => self.db_repair(apply, caller_uid).await,
            Op::Metrics => self.metrics().await,
        };
        let elapsed_ms = started.elapsed().as_millis() as u64;
        match result {
            Ok(data) => {
                debug!(op = op_name, elapsed_ms, "control reply ok");
                Response::ok(data)
            }
            Err((code, msg)) => {
                debug!(op = op_name, elapsed_ms, ?code, error = %msg, "control reply error");
                Response::err(code, msg)
            }
        }
    }

    async fn create(&self, mut record: TunnelRecord, verify: bool, caller_uid: u32) -> OpResult {
        // The owner comes from the peer credentials, never from the client's request.
        record.owner_uid = caller_uid;
        validate_record(&record).map_err(|e| fail(ErrorCode::InvalidInput, e.to_string()))?;
        self.ensure_name_free(&record.name).await?;
        for t in &record.target_hosts {
            if let Err(e) =
                session::check_key_file(std::path::Path::new(&t.key_path), record.owner_uid)
            {
                notice!(tunnel = %record.name, key = %t.key_path, uid = record.owner_uid, error = %e, "refused tunnel: key not usable by this caller");
                return Err(fail(ErrorCode::InvalidInput, format!("{}: {e}", t.host)));
            }
        }

        // Network checks run without the daemon lock, so other requests keep flowing.
        let roles = if verify {
            self.verify_targets(&record).await?
        } else {
            Vec::new()
        };

        let mut inner = self.inner.lock().await;
        if inner.tunnels.contains_key(&record.name) {
            return Err(fail(
                ErrorCode::AlreadyExists,
                format!("tunnel {} already exists", record.name),
            ));
        }
        let owned = inner
            .tunnels
            .values()
            .filter(|t| t.shared.record.owner_uid == caller_uid)
            .count();
        if inner.tunnels.len() >= MAX_TUNNELS || (caller_uid != 0 && owned >= MAX_TUNNELS_PER_USER)
        {
            return Err(fail(
                ErrorCode::Busy,
                format!("tunnel limit reached ({MAX_TUNNELS_PER_USER} per user, {MAX_TUNNELS} in total)"),
            ));
        }

        let now = now_secs();
        record.created_at = now;
        record.updated_at = now;

        let socket_path = self.socket_path(&record.name);
        let listener = self.bind_tunnel_socket(&socket_path, record.owner_uid)?;

        match inner.store.insert_if_absent(&record) {
            Ok(true) => {}
            Ok(false) => {
                drop(listener);
                remove_own_socket(&socket_path);
                return Err(fail(
                    ErrorCode::AlreadyExists,
                    format!("tunnel {} already exists", record.name),
                ));
            }
            Err(e) => {
                drop(listener);
                remove_own_socket(&socket_path);
                return Err(internal(e));
            }
        }

        let shared = self.new_shared(record.clone(), TunnelState::Idle);
        shared.set_swarm_roles(&roles);
        let accept = tunnel::spawn_accept_loop(listener, Arc::clone(&shared));
        let supervisor = tunnel::spawn_supervisor(Arc::clone(&shared));
        let detail = shared.detail(&socket_path);
        notice!(tunnel = %record.name, owner_uid = record.owner_uid, hosts = record.target_hosts.len(), "tunnel created");
        inner.tunnels.insert(
            record.name.clone(),
            Tunnel {
                shared,
                socket_path,
                accept_task: Some(accept),
                supervisor_task: Some(supervisor),
            },
        );
        to_value(detail)
    }

    async fn ensure_name_free(&self, name: &str) -> Result<(), (ErrorCode, String)> {
        let inner = self.inner.lock().await;
        if inner.tunnels.contains_key(name) {
            return Err(fail(
                ErrorCode::AlreadyExists,
                format!("tunnel {name} already exists"),
            ));
        }
        Ok(())
    }

    /// Reaches each target once and reads `/info`, then disconnects. An unreachable
    /// target is only logged, as long as at least one target is usable.
    async fn verify_targets(
        &self,
        record: &TunnelRecord,
    ) -> Result<Vec<(String, String)>, (ErrorCode, String)> {
        let settings = self.settings();
        let mut usable = 0usize;
        let mut problems = Vec::new();
        let mut roles: Vec<(String, String)> = Vec::new();

        for t in &record.target_hosts {
            let target = Target {
                host: t.host.clone(),
                port: t.port,
                user: t.user.clone(),
                key_path: t.key_path.clone().into(),
                owner_uid: record.owner_uid,
            };
            let sess = match session::connect(&target, record.host_key_policy, &settings).await {
                Ok(s) => {
                    crate::metrics::inc(&crate::metrics::SSH_CONNECTS_VERIFY);
                    s
                }
                Err(e) => {
                    problems.push(format!("{target}: {e}"));
                    continue;
                }
            };
            let info =
                session::docker_info(&sess, &record.remote_sock, settings.channel_timeout).await;
            let _ = sess
                .disconnect(Disconnect::ByApplication, "dockssh: verify done", "en")
                .await;
            match info {
                Err(e) => problems.push(format!("{target}: docker /info: {e}")),
                Ok(info) => {
                    // Any Docker host can be a target: standalone, Swarm manager, or
                    // Swarm worker. The role is reported by inspect, not enforced.
                    let role = session::swarm_role(&info);
                    info!(tunnel = %record.name, target = %target, role, "target verified");
                    roles.push((target.to_string(), role.to_string()));
                    usable += 1;
                }
            }
        }

        if usable == 0 {
            return Err(fail(
                ErrorCode::Conflict,
                format!("no target is usable: {}", problems.join("; ")),
            ));
        }
        for p in problems {
            warn!(tunnel = %record.name, "target skipped at create: {p}");
        }
        Ok(roles)
    }

    async fn destroy(&self, name: &str, force: bool, caller_uid: u32) -> OpResult {
        let mut inner = self.inner.lock().await;
        let (streams, owner) = {
            let t = inner
                .tunnels
                .get(name)
                .ok_or_else(|| fail(ErrorCode::NotFound, format!("no tunnel named {name}")))?;
            (t.shared.active_streams(), t.shared.record.owner_uid)
        };
        check_owner(caller_uid, owner, name)?;
        // Only streams in flight block a destroy. An open but idle session is closed
        // by destroy, and no client is cut off.
        if streams > 0 && !force {
            return Err(fail(
                ErrorCode::Busy,
                format!("tunnel {name} has {streams} stream(s) in flight; wait for them or pass --force"),
            ));
        }

        let mut tunnel = inner.tunnels.remove(name).expect("checked above");
        inner.store.remove(name).map_err(internal)?;
        drop(inner);

        tunnel.stop_tasks();
        tunnel.shared.close_session().await;
        remove_own_socket(&tunnel.socket_path);
        notice!(tunnel = %name, "tunnel destroyed");
        Ok(json!({ "name": name, "socket_path": tunnel.socket_path.display().to_string() }))
    }

    async fn list(&self) -> OpResult {
        let inner = self.inner.lock().await;
        let mut out: Vec<TunnelSummary> = inner.tunnels.values().map(summary_of).collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        to_value(out)
    }

    async fn inspect(&self, name: &str) -> OpResult {
        let inner = self.inner.lock().await;
        let t = inner
            .tunnels
            .get(name)
            .ok_or_else(|| fail(ErrorCode::NotFound, format!("no tunnel named {name}")))?;
        to_value(t.shared.detail(&t.socket_path))
    }

    async fn shared_of(&self, name: &str) -> Result<(Arc<Shared>, PathBuf), (ErrorCode, String)> {
        let inner = self.inner.lock().await;
        let t = inner
            .tunnels
            .get(name)
            .ok_or_else(|| fail(ErrorCode::NotFound, format!("no tunnel named {name}")))?;
        Ok((Arc::clone(&t.shared), t.socket_path.clone()))
    }

    async fn wake(&self, name: &str, caller_uid: u32) -> OpResult {
        let (shared, socket_path) = self.shared_of(name).await?;
        check_owner(caller_uid, shared.record.owner_uid, name)?;
        // Opening the SSH session can take seconds, so it runs without the daemon lock.
        match shared.ensure_session().await {
            Ok(session) => {
                // Refresh the Swarm role now, so inspect is right after a restart.
                if let Ok(info) = session::docker_info(
                    &session,
                    &shared.record.remote_sock,
                    shared.settings.channel_timeout,
                )
                .await
                {
                    shared.record_active_role(session::swarm_role(&info));
                }
                info!(tunnel = %name, "active");
                to_value(shared.detail(&socket_path))
            }
            Err(msg) => Err(fail(ErrorCode::TunnelFailed, msg)),
        }
    }

    async fn sleep(&self, name: &str, caller_uid: u32) -> OpResult {
        let (shared, socket_path) = self.shared_of(name).await?;
        check_owner(caller_uid, shared.record.owner_uid, name)?;
        shared
            .sleep()
            .await
            .map_err(|m| fail(ErrorCode::Conflict, m))?;
        to_value(shared.detail(&socket_path))
    }

    async fn prune(&self, dry_run: bool, caller_uid: u32) -> OpResult {
        let mut inner = self.inner.lock().await;
        let mut candidates: Vec<String> = inner
            .tunnels
            .iter()
            .filter(|(_, t)| {
                (caller_uid == 0 || t.shared.record.owner_uid == caller_uid)
                    && !matches!(
                        t.shared.state(),
                        TunnelState::Active | TunnelState::Draining
                    )
                    && t.shared.active_streams() == 0
                    && std::fs::symlink_metadata(&t.socket_path).is_err()
            })
            .map(|(name, _)| name.clone())
            .collect();
        candidates.sort();

        if !dry_run {
            let mut removed = Vec::new();
            for name in &candidates {
                if let Some(mut t) = inner.tunnels.remove(name) {
                    inner.store.remove(name).map_err(internal)?;
                    t.stop_tasks();
                    removed.push(Arc::clone(&t.shared));
                    info!(tunnel = %name, "pruned");
                }
            }
            drop(inner);
            for shared in removed {
                shared.close_session().await;
            }
        }
        Ok(json!({ "dry_run": dry_run, "candidates": candidates }))
    }

    async fn db_get(&self, name: &str) -> OpResult {
        let inner = self.inner.lock().await;
        match inner.store.get(name).map_err(internal)? {
            Some(rec) => to_value(rec),
            None => Err(fail(ErrorCode::NotFound, format!("no tunnel named {name}"))),
        }
    }

    async fn db_list(&self) -> OpResult {
        let inner = self.inner.lock().await;
        let (records, _corrupt) = inner.store.list().map_err(internal)?;
        to_value(records)
    }

    /// Prometheus text: process counters plus per-tunnel gauges and counters.
    async fn metrics(&self) -> OpResult {
        use crate::metrics::{counter, label};
        use std::fmt::Write as _;
        use std::sync::atomic::Ordering::Relaxed;

        let inner = self.inner.lock().await;
        let mut out = String::new();
        counter(
            &mut out,
            "dockssh_streams_served_total",
            "Client streams relayed.",
            crate::metrics::STREAMS_SERVED.load(Relaxed),
        );
        counter(
            &mut out,
            "dockssh_streams_refused_total",
            "Client requests refused with 503.",
            crate::metrics::STREAMS_REFUSED.load(Relaxed),
        );
        counter(
            &mut out,
            "dockssh_probes_ok_total",
            "Successful host probes.",
            crate::metrics::PROBES_OK.load(Relaxed),
        );
        counter(
            &mut out,
            "dockssh_probes_failed_total",
            "Failed host probes.",
            crate::metrics::PROBES_FAILED.load(Relaxed),
        );
        counter(
            &mut out,
            "dockssh_owner_refusals_total",
            "Changes refused because the caller is not the owner.",
            crate::metrics::OWNER_REFUSALS.load(Relaxed),
        );
        counter(
            &mut out,
            "dockssh_ssh_connects_wake_total",
            "SSH connections opened by the first request or a manual wake.",
            crate::metrics::SSH_CONNECTS_WAKE.load(Relaxed),
        );
        counter(
            &mut out,
            "dockssh_ssh_connects_reconnect_total",
            "SSH connections opened after the previous one was lost.",
            crate::metrics::SSH_CONNECTS_RECONNECT.load(Relaxed),
        );
        counter(
            &mut out,
            "dockssh_ssh_connects_failover_total",
            "SSH connections opened to a different host after a failure.",
            crate::metrics::SSH_CONNECTS_FAILOVER.load(Relaxed),
        );
        counter(
            &mut out,
            "dockssh_ssh_connects_verify_total",
            "SSH connections opened by create to verify a host.",
            crate::metrics::SSH_CONNECTS_VERIFY.load(Relaxed),
        );

        let _ = writeln!(
            out,
            "# HELP dockssh_tunnels Tunnels by state.\n# TYPE dockssh_tunnels gauge"
        );
        let mut by_state = std::collections::BTreeMap::new();
        for t in inner.tunnels.values() {
            *by_state
                .entry(format!("{:?}", t.shared.state()).to_lowercase())
                .or_insert(0u64) += 1;
        }
        for (state, n) in by_state {
            let _ = writeln!(out, "dockssh_tunnels{{state=\"{state}\"}} {n}");
        }

        let _ = writeln!(out, "# HELP dockssh_tunnel_active_streams Streams in flight per tunnel.\n# TYPE dockssh_tunnel_active_streams gauge");
        let _ = writeln!(out, "# HELP dockssh_tunnel_reconnects_total Sessions re-established per tunnel.\n# TYPE dockssh_tunnel_reconnects_total counter");
        let _ = writeln!(out, "# HELP dockssh_tunnel_failovers_total Active host changed after a failure.\n# TYPE dockssh_tunnel_failovers_total counter");
        for (name, t) in &inner.tunnels {
            let name = label(name);
            let (reconnects, failovers) = t.shared.counters();
            let _ = writeln!(
                out,
                "dockssh_tunnel_active_streams{{tunnel=\"{name}\"}} {}",
                t.shared.active_streams()
            );
            let _ = writeln!(
                out,
                "dockssh_tunnel_reconnects_total{{tunnel=\"{name}\"}} {reconnects}"
            );
            let _ = writeln!(
                out,
                "dockssh_tunnel_failovers_total{{tunnel=\"{name}\"}} {failovers}"
            );
        }
        to_value(out)
    }

    /// Reports what is damaged in the state database. With `apply`, backs up every
    /// raw entry first, then deletes the unreadable ones. Other findings are only
    /// reported. Root only.
    async fn db_repair(&self, apply: bool, caller_uid: u32) -> OpResult {
        if caller_uid != 0 {
            return Err(fail(ErrorCode::PermissionDenied, "db repair needs root"));
        }
        let inner = self.inner.lock().await;
        let raw = inner.store.scan().map_err(internal)?;
        let findings = crate::store::plan_repair(&raw);

        let mut backup = None;
        let mut deleted = 0usize;
        if apply && !findings.is_empty() {
            let path = self.write_backup(&raw)?;
            backup = Some(path.display().to_string());
            let keys: Vec<String> = findings
                .iter()
                .filter(|f| f.action == "delete")
                .map(|f| f.key.clone())
                .collect();
            deleted = inner.store.delete_keys(&keys).map_err(internal)?;
            info!(deleted, "db repair applied");
        }
        to_value(json!({
            "checked": raw.len(),
            "findings": findings,
            "applied": apply,
            "deleted": deleted,
            "backup": backup,
        }))
    }

    /// Writes every raw entry to a new file under `<state-dir>/backup`, mode 0600.
    fn write_backup(&self, raw: &[(String, Vec<u8>)]) -> Result<PathBuf, (ErrorCode, String)> {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = self.cfg.state_dir.join("backup");
        std::fs::create_dir_all(&dir).map_err(internal)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(internal)?;
        let ts = now_secs();
        let path = dir.join(format!("tunnels-{ts}.json"));
        let entries: Vec<serde_json::Value> = raw
            .iter()
            .map(|(k, v)| json!({ "key": k, "value": String::from_utf8_lossy(v) }))
            .collect();
        let body = serde_json::to_vec_pretty(&json!({ "taken_at": ts, "entries": entries }))
            .map_err(internal)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(internal)?;
        std::io::Write::write_all(&mut file, &body).map_err(internal)?;
        file.sync_all().map_err(internal)?;
        Ok(path)
    }
}

fn summary_of(t: &Tunnel) -> TunnelSummary {
    TunnelSummary {
        name: t.shared.record.name.clone(),
        state: t.shared.state(),
        socket_path: t.socket_path.display().to_string(),
        hosts: t.shared.record.target_hosts.len(),
        active_streams: t.shared.active_streams(),
    }
}

fn to_value(v: impl serde::Serialize) -> OpResult {
    serde_json::to_value(v).map_err(internal)
}

/// Real uid of this process, read from /proc, for the startup notice.
fn current_uid() -> u32 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|l| l.strip_prefix("Uid:"))
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|uid| uid.parse().ok())
        })
        .unwrap_or(u32::MAX)
}

/// Only the tunnel's owner or root may change or remove it. Any local user may list and
/// inspect tunnels.
fn check_owner(caller_uid: u32, owner_uid: u32, name: &str) -> Result<(), (ErrorCode, String)> {
    if caller_uid == 0 || caller_uid == owner_uid {
        return Ok(());
    }
    crate::metrics::inc(&crate::metrics::OWNER_REFUSALS);
    notice!(tunnel = %name, caller_uid, owner_uid, "refused: caller is not the owner");
    Err(fail(
        ErrorCode::PermissionDenied,
        format!("tunnel {name} belongs to uid {owner_uid}; only that user or root may change it"),
    ))
}

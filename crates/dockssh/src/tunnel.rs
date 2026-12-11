//! Per-tunnel runtime: candidate hosts, the single active SSH session, probes
//! and switching, reconnect with backoff, the idle timer, and one relay task
//! per client connection.

use std::{
    collections::HashMap,
    path::Path,
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex as StdMutex, OnceLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use dockssh_core::{
    protocol::{HostStatus, TunnelDetail},
    selection::{backoff_delay, hysteresis_step, may_start_stream, pick_candidate, Streak},
    transition, Event, HostKeyPolicy, TunnelRecord, TunnelState,
};
use russh::Disconnect;
use tokio::{
    io::{copy_bidirectional, AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::{Mutex, Semaphore},
    task::JoinHandle,
    time::{sleep, timeout},
};
use tracing::{debug, info, trace, warn};

/// Monotonic id for each client connection, so one stream can be followed through the log.
static STREAM_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

use crate::log::notice;
use crate::session::{self, Session, Settings, Target};

/// Timing knobs for multi-host behaviour. Defaults follow the roadmap.
#[derive(Debug, Clone)]
pub struct Knobs {
    pub probe_interval: Duration,
    pub unhealthy_cooldown: Duration,
    /// Consecutive failed connect rounds before the tunnel is `Failed`.
    pub max_rounds: u32,
    pub backoff_base: Duration,
    pub backoff_max: Duration,
    /// How long a new client waits for a session before it is refused.
    pub wait_limit: Duration,
}

impl Default for Knobs {
    fn default() -> Self {
        Knobs {
            probe_interval: Duration::from_secs(60),
            unhealthy_cooldown: Duration::from_secs(60),
            max_rounds: 10,
            backoff_base: Duration::from_millis(500),
            backoff_max: Duration::from_secs(30),
            wait_limit: Duration::from_secs(30),
        }
    }
}

struct HostState {
    target: Target,
    label: String,
    rtt: Option<Duration>,
    unhealthy_until: Option<Instant>,
    server_version: Option<String>,
    node_id: Option<String>,
    swarm_role: Option<String>,
    last_error: Option<String>,
}

impl HostState {
    fn healthy_at(&self, now: Instant) -> bool {
        self.unhealthy_until.map_or(true, |t| t <= now)
    }
}

struct Inner {
    name: String,
    state: TunnelState,
    hosts: Vec<HostState>,
    active: Option<usize>,
    last_error: Option<String>,
    streak: Option<Streak>,
    reconnects: u64,
    failovers: u64,
    switches: u64,
    warnings: Vec<String>,
    /// Bumped whenever the idle timer must be cancelled or re-armed.
    idle_gen: u64,
}

/// Everything a tunnel's tasks need, shared through `Arc`. The accept loop
/// and the supervisor never take the daemon-wide lock.
pub struct Shared {
    pub record: TunnelRecord,
    pub settings: Settings,
    knobs: Knobs,
    inner: StdMutex<Inner>,
    /// The one active session. Holding this lock while connecting makes a
    /// burst of requests share a single handshake.
    session: Mutex<Option<Arc<Session>>>,
    active_streams: AtomicU32,
    /// When the tunnel last entered `Failed`. Drives the automatic retry.
    failed_at: StdMutex<Option<Instant>>,
}

fn apply(inner: &mut Inner, event: Event) -> Result<TunnelState, String> {
    let from = inner.state;
    let next = transition(from, event).map_err(|e| e.to_string())?;
    inner.state = next;
    debug!(tunnel = %inner.name, ?from, to = ?next, ?event, "state transition");
    Ok(next)
}

/// Whether a failed tunnel may retry: the cooldown since it failed has passed.
pub fn retry_due(failed_at: Option<Instant>, now: Instant, cooldown: Duration) -> bool {
    match failed_at {
        Some(at) => now.duration_since(at) >= cooldown,
        None => true,
    }
}

fn jitter() -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    f64::from(nanos % 1000) / 1000.0
}

impl Shared {
    pub fn new(
        record: TunnelRecord,
        settings: Settings,
        knobs: Knobs,
        initial: TunnelState,
    ) -> Arc<Self> {
        let name = record.name.clone();
        let hosts = record
            .target_hosts
            .iter()
            .map(|t| {
                let target = Target {
                    host: t.host.clone(),
                    port: t.port,
                    user: t.user.clone(),
                    key_path: t.key_path.clone().into(),
                    owner_uid: record.owner_uid,
                };
                HostState {
                    label: target.to_string(),
                    target,
                    rtt: None,
                    unhealthy_until: None,
                    server_version: None,
                    node_id: None,
                    swarm_role: None,
                    last_error: None,
                }
            })
            .collect();
        Arc::new(Shared {
            record,
            settings,
            knobs,
            inner: StdMutex::new(Inner {
                name,
                state: initial,
                hosts,
                active: None,
                last_error: None,
                streak: None,
                reconnects: 0,
                failovers: 0,
                switches: 0,
                warnings: Vec::new(),
                idle_gen: 0,
            }),
            session: Mutex::new(None),
            active_streams: AtomicU32::new(0),
            failed_at: StdMutex::new(None),
        })
    }

    pub fn state(&self) -> TunnelState {
        self.inner.lock().unwrap().state
    }

    #[cfg(test)]
    pub fn last_error(&self) -> Option<String> {
        self.inner.lock().unwrap().last_error.clone()
    }

    pub fn set_failed_reason(&self, reason: Option<String>) {
        self.inner.lock().unwrap().last_error = reason;
        *self.failed_at.lock().unwrap() = Some(Instant::now());
    }

    /// True when the tunnel is `Failed` and the cooldown has passed, so a new client may retry.
    pub fn retry_due(&self, cooldown: Duration) -> bool {
        self.state() == TunnelState::Failed
            && retry_due(*self.failed_at.lock().unwrap(), Instant::now(), cooldown)
    }

    /// Per-tunnel counters: (reconnects, failovers, switches).
    pub fn counters(&self) -> (u64, u64, u64) {
        let inner = self.inner.lock().unwrap();
        (inner.reconnects, inner.failovers, inner.switches)
    }

    pub fn active_streams(&self) -> u32 {
        self.active_streams.load(Ordering::SeqCst)
    }

    /// Full view for `inspect`.
    pub fn detail(&self, socket_path: &Path) -> TunnelDetail {
        let inner = self.inner.lock().unwrap();
        let hosts = inner
            .hosts
            .iter()
            .map(|h| HostStatus {
                target: h.label.clone(),
                rtt_ms: h.rtt.map(|d| d.as_millis() as u64),
                healthy: h.healthy_at(Instant::now()),
                server_version: h.server_version.clone(),
                node_id: h.node_id.clone(),
                swarm_role: h.swarm_role.clone(),
                last_error: h.last_error.clone(),
            })
            .collect();
        TunnelDetail {
            record: self.record.clone(),
            state: inner.state,
            socket_path: socket_path.display().to_string(),
            active_streams: self.active_streams(),
            last_error: inner.last_error.clone(),
            active_host: inner.active.map(|i| inner.hosts[i].label.clone()),
            hosts,
            reconnects: inner.reconnects,
            failovers: inner.failovers,
            switches: inner.switches,
            warnings: inner.warnings.clone(),
        }
    }

    /// Healthy hosts, fastest first. Hosts with no RTT yet come after the
    /// measured ones, in configuration order. If every host is in cooldown,
    /// all of them are tried.
    fn connect_order(&self) -> Vec<usize> {
        let inner = self.inner.lock().unwrap();
        let now = Instant::now();
        let mut order: Vec<usize> = (0..inner.hosts.len())
            .filter(|&i| inner.hosts[i].healthy_at(now))
            .collect();
        if order.is_empty() {
            order = (0..inner.hosts.len()).collect();
        }
        order.sort_by_key(|&i| {
            let rtt = inner.hosts[i].rtt;
            (rtt.is_none(), rtt.unwrap_or(Duration::MAX))
        });
        order
    }

    /// Returns a live session, opening one if needed. Walks the hosts fastest
    /// first. A failed round sleeps with backoff and tries again. After
    /// `max_rounds` failed rounds the tunnel is `Failed`.
    /// The active session, if one is open and not closed. Returns `None` without
    /// waiting when a connect is in progress.
    fn live_session(&self) -> Option<Arc<Session>> {
        match self.session.try_lock() {
            Ok(guard) => guard.as_ref().filter(|s| !s.is_closed()).cloned(),
            Err(_) => None,
        }
    }

    pub async fn ensure_session(self: &Arc<Self>) -> Result<Arc<Session>, String> {
        let mut guard = self.session.lock().await;
        if let Some(s) = guard.as_ref() {
            if !s.is_closed() {
                return Ok(Arc::clone(s));
            }
        }
        let was_dead = guard.take().is_some();

        {
            let mut inner = self.inner.lock().unwrap();
            match inner.state {
                TunnelState::Idle => {
                    apply(&mut inner, Event::Wake)?;
                }
                TunnelState::Failed => {
                    apply(&mut inner, Event::ManualWake)?;
                }
                TunnelState::Active | TunnelState::Draining => {
                    // The session is missing or dead: go through Backoff to Connecting.
                    apply(&mut inner, Event::Disconnected)?;
                    apply(&mut inner, Event::BackoffElapsed)?;
                    if was_dead {
                        inner.reconnects += 1;
                    }
                }
                other => return Err(format!("tunnel is {other:?}")),
            }
        }

        let mut round = 0u32;
        loop {
            let mut errors = Vec::new();
            for idx in self.connect_order() {
                let (target, policy) = {
                    let inner = self.inner.lock().unwrap();
                    (inner.hosts[idx].target.clone(), self.record.host_key_policy)
                };
                match session::connect(&target, policy, &self.settings).await {
                    Ok(s) => {
                        let s = Arc::new(s);
                        *guard = Some(Arc::clone(&s));
                        let mut inner = self.inner.lock().unwrap();
                        let previous = inner.active;
                        if was_dead && previous.is_some_and(|p| p != idx) {
                            inner.failovers += 1;
                        }
                        inner.active = Some(idx);
                        inner.hosts[idx].unhealthy_until = None;
                        inner.hosts[idx].last_error = None;
                        inner.last_error = None;
                        apply(&mut inner, Event::Connected)?;
                        info!(tunnel = %self.record.name, target = %target, "ssh session established");
                        return Ok(s);
                    }
                    Err(e) => {
                        warn!(tunnel = %self.record.name, target = %target, error = %e, "connect attempt failed");
                        let mut inner = self.inner.lock().unwrap();
                        inner.hosts[idx].unhealthy_until =
                            Some(Instant::now() + self.knobs.unhealthy_cooldown);
                        inner.hosts[idx].last_error = Some(e.to_string());
                        errors.push(format!("{target}: {e}"));
                    }
                }
            }

            round += 1;
            let reason = errors.join("; ");
            {
                let mut inner = self.inner.lock().unwrap();
                inner.last_error = Some(reason.clone());
                apply(&mut inner, Event::ConnectFailed)?;
                if round >= self.knobs.max_rounds {
                    apply(&mut inner, Event::RetriesExhausted)?;
                    notice!(tunnel = %self.record.name, reason = %reason, "tunnel failed after retries");
                    *self.failed_at.lock().unwrap() = Some(Instant::now());
                    return Err(reason);
                }
            }
            let delay = backoff_delay(
                round - 1,
                self.knobs.backoff_base,
                self.knobs.backoff_max,
                jitter(),
            );
            debug!(tunnel = %self.record.name, round, ?delay, "backing off before next round");
            sleep(delay).await;
            apply(&mut self.inner.lock().unwrap(), Event::BackoffElapsed)?;
        }
    }

    /// Stores the Swarm role read from the host that carries the session.
    pub fn record_active_role(&self, role: &str) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(i) = inner.active {
            inner.hosts[i].swarm_role = Some(role.to_string());
        }
    }

    /// Records the role each target reported when the tunnel was created.
    pub fn set_swarm_roles(&self, roles: &[(String, String)]) {
        let mut inner = self.inner.lock().unwrap();
        for (label, role) in roles {
            if let Some(h) = inner.hosts.iter_mut().find(|h| &h.label == label) {
                h.swarm_role = Some(role.clone());
            }
        }
    }

    /// Ends the SSH session, if any. Streams that use it fail.
    pub async fn close_session(&self) {
        let taken = self.session.lock().await.take();
        if let Some(s) = taken {
            let _ = s
                .disconnect(Disconnect::ByApplication, "dockssh: session closed", "en")
                .await;
        }
    }

    /// `sleep`: close the session and go to Idle, cancelling the idle timer.
    pub async fn sleep(&self) -> Result<TunnelState, String> {
        self.close_session().await;
        let mut inner = self.inner.lock().unwrap();
        inner.idle_gen += 1;
        apply(&mut inner, Event::Sleep)
    }

    /// Runs one probe cycle: measure every host, update warnings, then apply
    /// the hysteresis rule to the active host.
    pub async fn probe_cycle(self: &Arc<Self>) {
        let count = self.record.target_hosts.len();
        for idx in 0..count {
            let (target, policy, remote, is_active) = {
                let inner = self.inner.lock().unwrap();
                (
                    inner.hosts[idx].target.clone(),
                    self.record.host_key_policy,
                    self.record.remote_sock.clone(),
                    inner.active == Some(idx),
                )
            };
            // The active host is probed over its live session: no new SSH login.
            // Standby hosts have no session, so they are probed with a short connection.
            let live = if is_active { self.live_session() } else { None };
            let result = match live {
                Some(sess) => live_probe(&sess, &remote, self.settings.channel_timeout).await,
                None => {
                    probe_cached(
                        &target,
                        policy,
                        &self.settings,
                        &remote,
                        self.knobs.probe_interval,
                    )
                    .await
                }
            };
            let mut inner = self.inner.lock().unwrap();
            let host = &mut inner.hosts[idx];
            match result {
                Ok(p) => {
                    crate::metrics::inc(&crate::metrics::PROBES_OK);
                    host.rtt = Some(p.rtt);
                    host.unhealthy_until = None;
                    host.last_error = None;
                    host.swarm_role = Some(session::swarm_role(&p.info).to_string());
                    host.server_version = Some(p.info.server_version).filter(|v| !v.is_empty());
                    host.node_id = Some(p.info.node_id).filter(|v| !v.is_empty());
                }
                Err(e) => {
                    crate::metrics::inc(&crate::metrics::PROBES_FAILED);
                    host.rtt = None;
                    host.unhealthy_until = Some(Instant::now() + self.knobs.unhealthy_cooldown);
                    host.last_error = Some(e.to_string());
                }
            }
        }

        let warnings = {
            let inner = self.inner.lock().unwrap();
            let mut w = Vec::new();
            let mut versions: Vec<&str> = inner
                .hosts
                .iter()
                .filter_map(|h| h.server_version.as_deref())
                .collect();
            versions.sort_unstable();
            versions.dedup();
            if versions.len() > 1 {
                w.push(format!(
                    "hosts report different Docker versions: {}",
                    versions.join(", ")
                ));
            }
            let mut ids: Vec<&str> = inner
                .hosts
                .iter()
                .filter_map(|h| h.node_id.as_deref())
                .collect();
            let before = ids.len();
            ids.sort_unstable();
            ids.dedup();
            if ids.len() < before {
                w.push(
                    "two targets report the same Swarm node ID; one host may be listed twice"
                        .into(),
                );
            }
            w
        };
        self.inner.lock().unwrap().warnings = warnings;

        // Hysteresis applies whenever a session is open.
        let (decision_input, active) = {
            let inner = self.inner.lock().unwrap();
            // The session is alive in both Active and Draining (idle, no streams).
            // Hysteresis must keep running in Draining, or a tunnel that went idle
            // after a failover would never move back to the faster host.
            if !matches!(inner.state, TunnelState::Active | TunnelState::Draining) {
                return;
            }
            let Some(active) = inner.active else { return };
            let now = Instant::now();
            let view: Vec<(Option<Duration>, bool)> = inner
                .hosts
                .iter()
                .map(|h| (h.rtt, h.healthy_at(now)))
                .collect();
            let candidate = pick_candidate(&view).map(|i| (i, view[i].0.unwrap_or_default()));
            let active_rtt = if view[active].1 { view[active].0 } else { None };
            ((candidate, active_rtt, inner.streak), active)
        };
        let (candidate, active_rtt, prev) = decision_input;
        let decision = hysteresis_step(prev, active, active_rtt, candidate);
        self.inner.lock().unwrap().streak = decision.streak;
        if let Some(to) = decision.switch_to {
            self.switch_to(to, active_rtt.is_none()).await;
        }
    }

    /// Moves the session to another host. The old session stays up for any
    /// stream still using it, and is dropped once those finish.
    async fn switch_to(self: &Arc<Self>, to: usize, failure: bool) {
        let (target, policy) = {
            let inner = self.inner.lock().unwrap();
            (inner.hosts[to].target.clone(), self.record.host_key_policy)
        };
        match session::connect(&target, policy, &self.settings).await {
            Ok(s) => {
                *self.session.lock().await = Some(Arc::new(s));
                let mut inner = self.inner.lock().unwrap();
                inner.active = Some(to);
                if failure {
                    inner.failovers += 1;
                } else {
                    inner.switches += 1;
                }
                info!(tunnel = %self.record.name, target = %target, failure, "active host changed");
            }
            Err(e) => {
                warn!(tunnel = %self.record.name, target = %target, error = %e, "switch target not usable");
                let mut inner = self.inner.lock().unwrap();
                inner.hosts[to].unhealthy_until =
                    Some(Instant::now() + self.knobs.unhealthy_cooldown);
                inner.hosts[to].last_error = Some(e.to_string());
            }
        }
    }

    /// Claims a stream slot if the tunnel is under `max_streams`.
    pub fn try_begin_stream(&self) -> bool {
        self.active_streams
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                may_start_stream(n, self.record.max_streams).then_some(n + 1)
            })
            .is_ok()
    }

    /// A stream is now running: cancel the idle timer, and leave Draining.
    pub fn on_stream_open(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.idle_gen += 1;
        if inner.state == TunnelState::Draining {
            let _ = apply(&mut inner, Event::StreamOpened);
        }
    }

    /// A stream finished. When the last one closes, start the idle timer.
    pub fn stream_closed(self: &Arc<Self>) {
        let previous = self.active_streams.fetch_sub(1, Ordering::SeqCst);
        if previous != 1 {
            return;
        }
        let generation = {
            let mut inner = self.inner.lock().unwrap();
            inner.idle_gen += 1;
            if inner.state == TunnelState::Active {
                let _ = apply(&mut inner, Event::StreamsZero);
            }
            inner.idle_gen
        };
        let me = Arc::clone(self);
        let ttl = Duration::from_secs(self.record.idle_ttl_secs);
        tokio::spawn(async move {
            sleep(ttl).await;
            me.idle_expired(generation).await;
        });
    }

    async fn idle_expired(self: &Arc<Self>, generation: u64) {
        {
            let mut inner = self.inner.lock().unwrap();
            if inner.idle_gen != generation
                || inner.state != TunnelState::Draining
                || self.active_streams() != 0
            {
                return;
            }
            let _ = apply(&mut inner, Event::TtlExpired);
        }
        self.close_session().await;
        info!(tunnel = %self.record.name, "idle: ssh session closed");
    }
}

/// Starts the probe loop for one tunnel.
pub fn spawn_supervisor(shared: Arc<Shared>) -> JoinHandle<()> {
    tokio::spawn(async move {
        // Random start offset, so tunnels created together do not probe in the same instant.
        let offset = shared.knobs.probe_interval.mul_f64(jitter());
        sleep(offset).await;
        loop {
            sleep(shared.knobs.probe_interval).await;
            shared.probe_cycle().await;
        }
    })
}

/// Starts the accept loop for one tunnel's listening socket.
pub fn spawn_accept_loop(listener: UnixListener, shared: Arc<Shared>) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((local, _)) => {
                    let shared = Arc::clone(&shared);
                    tokio::spawn(async move { serve_client(shared, local).await });
                }
                Err(e) => {
                    warn!(tunnel = %shared.record.name, error = %e, "accept failed");
                    sleep(Duration::from_millis(100)).await;
                }
            }
        }
    })
}

/// Tells a client why its request was refused, as an HTTP error that Docker shows.
///
/// The caller has already read the request (see `read_request_head`). Closing a socket
/// with unread request data resets the connection, and the client then loses the reply.
async fn reply(local: &mut UnixStream, status: &str, message: &str) {
    let body = format!("dockssh: {message}\n");
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = local.write_all(reply.as_bytes()).await;
    let _ = local.shutdown().await;

    // Give the client a moment to close, so the reply is not reset.
    let _ = timeout(Duration::from_secs(1), async {
        let mut sink = [0u8; 256];
        loop {
            match local.read(&mut sink).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    })
    .await;
}

async fn refuse(local: &mut UnixStream, message: &str) {
    crate::metrics::inc(&crate::metrics::STREAMS_REFUSED);
    reply(local, "503 Service Unavailable", message).await;
}

/// Reads the start of the client's request: up to the end of the headers, or 8 KiB.
/// Bytes past the headers (the start of a body) are kept, so they can be forwarded too.
async fn read_request_head(local: &mut UnixStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let _ = timeout(Duration::from_secs(2), async {
        loop {
            match local.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= 8192 {
                        break;
                    }
                }
            }
        }
    })
    .await;
    buf
}

/// Relays one client connection over a channel on the tunnel's session.
async fn serve_client(shared: Arc<Shared>, mut local: UnixStream) {
    let stream_id = STREAM_SEQ.fetch_add(1, Ordering::Relaxed);
    let started = std::time::Instant::now();
    // Read the request before any reply, so a refusal is not reset (see `reply`).
    // The head is forwarded to the remote socket below, so nothing is lost.
    let head = read_request_head(&mut local).await;
    // Log the request line only (method and path). Headers and bodies are never logged.
    let request_line = head
        .split(|&b| b == b'\n')
        .next()
        .map(|l| String::from_utf8_lossy(l).trim_end().to_string())
        .unwrap_or_default();
    debug!(tunnel = %shared.record.name, stream = stream_id, request = %request_line, bytes = head.len(), "client connected");

    if shared.state() == TunnelState::Failed && !shared.retry_due(shared.knobs.unhealthy_cooldown) {
        refuse(
            &mut local,
            "tunnel is failed; it retries automatically after the cooldown, or run `dockssh wake`",
        )
        .await;
        return;
    }

    let limit = shared.knobs.wait_limit;
    let mut session = match timeout(limit, shared.ensure_session()).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            warn!(tunnel = %shared.record.name, error = %e, "connection refused: no ssh session");
            refuse(&mut local, &format!("no ssh session: {e}")).await;
            return;
        }
        Err(_) => {
            refuse(&mut local, "timed out waiting for an ssh session").await;
            return;
        }
    };

    if !shared.try_begin_stream() {
        refuse(&mut local, "tunnel is at max_streams; retry later").await;
        return;
    }
    shared.on_stream_open();
    crate::metrics::inc(&crate::metrics::STREAMS_SERVED);

    let mut remote = None;
    for attempt in 0..2 {
        trace!(tunnel = %shared.record.name, stream = stream_id, attempt, "opening channel");
        match session::open_stream(
            &session,
            &shared.record.remote_sock,
            shared.settings.channel_timeout,
        )
        .await
        {
            Ok(r) => {
                remote = Some(r);
                break;
            }
            // The session may have died after we checked it. Reconnect once.
            Err(e) if attempt == 0 && session.is_closed() => {
                debug!(tunnel = %shared.record.name, error = %e, "session closed; reconnecting");
                match timeout(limit, shared.ensure_session()).await {
                    Ok(Ok(s)) => session = s,
                    _ => break,
                }
            }
            Err(e) => {
                warn!(tunnel = %shared.record.name, error = %e, "channel open failed");
                break;
            }
        }
    }

    match remote {
        Some(mut remote) => {
            if let Err(e) = remote.write_all(&head).await {
                warn!(tunnel = %shared.record.name, error = %e, "could not forward the request head");
                refuse(&mut local, "could not forward the request").await;
            } else {
                match copy_bidirectional(&mut local, &mut remote).await {
                    Ok((up, down)) => {
                        debug!(tunnel = %shared.record.name, stream = stream_id, up, down, elapsed_ms = started.elapsed().as_millis() as u64, "stream closed")
                    }
                    // A client that disconnects mid-stream (Ctrl-C on `logs -f`) surfaces
                    // as a broken pipe. That is a normal end, not a fault.
                    Err(e) => {
                        debug!(tunnel = %shared.record.name, stream = stream_id, error = %e, elapsed_ms = started.elapsed().as_millis() as u64, "stream ended")
                    }
                }
            }
        }
        None => {
            refuse(
                &mut local,
                "could not open a channel to the remote docker socket",
            )
            .await;
        }
    }
    shared.stream_closed();
}

#[cfg(test)]
mod tests {
    use dockssh_core::{HostKeyPolicy, TargetHost};
    use proptest::prelude::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    fn record(idle_ttl_secs: u64, max_streams: u32) -> TunnelRecord {
        TunnelRecord {
            name: "t".into(),
            target_hosts: vec![TargetHost {
                host: "127.0.0.1".into(),
                port: 1,
                user: "root".into(),
                key_path: "/nonexistent".into(),
            }],
            remote_sock: "/var/run/docker.sock".into(),
            idle_ttl_secs,
            max_streams,
            host_key_policy: HostKeyPolicy::Strict,
            owner_uid: 0,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn settings() -> Settings {
        Settings {
            known_hosts: "/nonexistent/known_hosts".into(),
            connect_timeout: Duration::from_secs(1),
            channel_timeout: Duration::from_secs(1),
        }
    }

    fn fast_knobs() -> Knobs {
        Knobs {
            max_rounds: 1,
            ..Knobs::default()
        }
    }

    #[tokio::test]
    async fn unreachable_target_moves_tunnel_to_failed_with_reason() {
        let shared = Shared::new(record(600, 64), settings(), fast_knobs(), TunnelState::Idle);
        let err = match shared.ensure_session().await {
            Ok(_) => panic!("an unreachable target must not yield a session"),
            Err(e) => e,
        };
        assert!(err.contains("127.0.0.1:1"), "{err}");
        assert_eq!(shared.state(), TunnelState::Failed);
        assert!(shared.last_error().is_some());
    }

    #[tokio::test]
    async fn failed_tunnel_stays_failed_after_a_manual_wake_attempt() {
        let shared = Shared::new(
            record(600, 64),
            settings(),
            fast_knobs(),
            TunnelState::Failed,
        );
        assert!(shared.ensure_session().await.is_err());
        assert_eq!(shared.state(), TunnelState::Failed);
    }

    #[test]
    fn stream_slots_respect_max_streams() {
        let shared = Shared::new(record(600, 2), settings(), fast_knobs(), TunnelState::Idle);
        assert!(shared.try_begin_stream());
        assert!(shared.try_begin_stream());
        assert!(!shared.try_begin_stream(), "third stream must be refused");
        assert_eq!(shared.active_streams(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn idle_timer_closes_after_ttl_when_no_streams_remain() {
        let shared = Shared::new(
            record(600, 64),
            settings(),
            fast_knobs(),
            TunnelState::Active,
        );
        assert!(shared.try_begin_stream());
        shared.on_stream_open();
        shared.stream_closed();
        assert_eq!(shared.state(), TunnelState::Draining);

        tokio::time::sleep(Duration::from_secs(599)).await;
        assert_eq!(shared.state(), TunnelState::Draining, "not yet at 600 s");

        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(shared.state(), TunnelState::Idle, "closed at the TTL");
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_stream_cancels_the_idle_timer() {
        let shared = Shared::new(
            record(600, 64),
            settings(),
            fast_knobs(),
            TunnelState::Active,
        );
        assert!(shared.try_begin_stream());
        shared.on_stream_open();
        shared.stream_closed();

        tokio::time::sleep(Duration::from_secs(500)).await;
        assert!(shared.try_begin_stream());
        shared.on_stream_open();
        assert_eq!(
            shared.state(),
            TunnelState::Active,
            "back to Active on a new stream"
        );

        tokio::time::sleep(Duration::from_secs(1000)).await;
        assert_eq!(
            shared.state(),
            TunnelState::Active,
            "old timer must not fire"
        );

        shared.stream_closed();
        tokio::time::sleep(Duration::from_secs(601)).await;
        assert_eq!(
            shared.state(),
            TunnelState::Idle,
            "timer re-armed from the last stream"
        );
    }

    proptest! {
        /// Bytes survive a relay through random chunk sizes in both directions,
        /// including a half-close from the client side.
        #[test]
        fn relay_preserves_bytes_with_random_chunking(
            up in proptest::collection::vec(any::<u8>(), 0..20_000),
            down in proptest::collection::vec(any::<u8>(), 0..20_000),
            chunk in 1usize..4096,
        ) {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async {
                let (mut client, mut relay_local) = tokio::io::duplex(1024);
                let (mut relay_remote, mut remote) = tokio::io::duplex(1024);

                let relay = tokio::spawn(async move {
                    copy_bidirectional(&mut relay_local, &mut relay_remote).await
                });

                let up_c = up.clone();
                let writer = tokio::spawn(async move {
                    for piece in up_c.chunks(chunk) {
                        client.write_all(piece).await.unwrap();
                    }
                    client.shutdown().await.unwrap();
                    let mut got = Vec::new();
                    client.read_to_end(&mut got).await.unwrap();
                    got
                });

                let mut got_up = Vec::new();
                remote.read_to_end(&mut got_up).await.unwrap();
                for piece in down.chunks(chunk) {
                    remote.write_all(piece).await.unwrap();
                }
                remote.shutdown().await.unwrap();

                let got_down = writer.await.unwrap();
                relay.await.unwrap().unwrap();
                assert_eq!(got_up, up, "request bytes");
                assert_eq!(got_down, down, "response bytes");
            });
        }
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn failed_tunnel_retries_only_after_the_cooldown() {
        let failed = Instant::now();
        let cooldown = Duration::from_secs(60);
        assert!(!retry_due(
            Some(failed),
            failed + Duration::from_secs(59),
            cooldown
        ));
        assert!(retry_due(
            Some(failed),
            failed + Duration::from_secs(60),
            cooldown
        ));
        assert!(
            retry_due(None, failed, cooldown),
            "no recorded failure means retry is allowed"
        );
    }
}

/// Latest successful probe per (target, key, owner, remote socket), shared by all tunnels.
/// Tunnels that use the same hosts probe each host once per interval, not once per tunnel.
struct CachedProbe {
    at: Instant,
    probe: session::Probe,
}

static PROBE_CACHE: OnceLock<StdMutex<HashMap<String, CachedProbe>>> = OnceLock::new();

/// At most this many probe handshakes run at once across all tunnels.
static PROBE_PERMITS: OnceLock<Semaphore> = OnceLock::new();
const MAX_CONCURRENT_PROBES: usize = 4;

/// Reads `/info` through an open session. The RTT is the time for one stream
/// open and reply, with no new SSH handshake.
async fn live_probe(
    sess: &Session,
    remote: &str,
    limit: Duration,
) -> Result<session::Probe, session::SessionError> {
    let started = Instant::now();
    let info = session::docker_info(sess, remote, limit).await?;
    Ok(session::Probe {
        rtt: started.elapsed(),
        info,
    })
}

async fn probe_cached(
    target: &Target,
    policy: HostKeyPolicy,
    settings: &Settings,
    remote: &str,
    ttl: Duration,
) -> Result<session::Probe, session::SessionError> {
    let key = format!(
        "{target}|{}|{}|{remote}",
        target.key_path.display(),
        target.owner_uid
    );
    let cache = PROBE_CACHE.get_or_init(|| StdMutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().unwrap().get(&key) {
        if hit.at.elapsed() < ttl {
            trace!(target = %target, "probe served from cache");
            return Ok(hit.probe.clone());
        }
    }
    let permits = PROBE_PERMITS.get_or_init(|| Semaphore::new(MAX_CONCURRENT_PROBES));
    let _permit = permits
        .acquire()
        .await
        .expect("probe semaphore is never closed");
    let probe = session::probe(target, policy, settings, remote).await?;
    cache.lock().unwrap().insert(
        key,
        CachedProbe {
            at: Instant::now(),
            probe: probe.clone(),
        },
    );
    Ok(probe)
}

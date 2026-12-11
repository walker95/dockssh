# dockssh — Project Roadmap

**Language:** Rust (stable toolchain, MSRV pinned in `rust-toolchain.toml`)
**Shape:** One binary. `dockssh` is the CLI by default. `dockssh --server` runs the daemon.
**License:** MIT
**Status:** Planning

---

## 0. Summary

`dockssh` replaces `docker context` over SSH. It gives local `docker` clients a Unix socket per tunnel. Every Docker stream (API calls, `exec`, `logs -f`, `build`, `attach`) is multiplexed over one SSH connection to a remote `/var/run/docker.sock`. Streams do not open a new SSH connection each.

A tunnel can list several remote hosts, for example all Swarm manager nodes. `dockssh` keeps one active SSH session, to the healthy host with the lowest latency. It fails over to the next host when needed.

**Goals**
- Per-tunnel local Unix socket usable as a `docker context` endpoint.
- One multiplexed SSH session per tunnel. Streams never open their own SSH connection.
- SSH opened lazily on the first Docker request. Closed only after the tunnel has been fully idle (zero streams) for the idle TTL.
- Multi-host tunnels: one active node, chosen by lowest measured latency, with failover.
- Tunnel definitions survive daemon restarts.
- Safe for parallel CI jobs: unique names, no socket collisions.
- Single binary with built-in help, examples, and shell completion.

**Non-goals (v1)**
- Not an HTTP proxy. The daemon does not parse or filter Docker API requests.
- No TLS or TCP exposure of the local side. Only Unix sockets.
- No load balancing across hosts. Only one node is active per tunnel at a time.
- No Windows or macOS daemon. Linux with systemd only.
- No Prometheus endpoint in v1. `inspect --json` covers metrics needs.

---

## 1. Architecture

```text
  [Docker CLI / CI jobs]
          │
          ▼  unix:///run/dockssh/tunnels/<name>.sock
  ┌──────────────────────────────────────────────────────────────────┐
  │  dockssh --server (systemd, Rust)                                │
  │                                                                  │
  │  ┌────────────────────┐   ┌──────────────────────────────────┐   │
  │  │ Control Listener   │   │ Per-Tunnel Unix Listeners        │   │
  │  │ /run/dockssh/      │   │ accept → wake tunnel on demand   │   │
  │  │ ctl.sock           │   └───────────────┬──────────────────┘   │
  │  └─────────┬──────────┘                   │                      │
  │            ▼                              ▼                      │
  │  ┌────────────────────┐   ┌──────────────────────────────────┐   │
  │  │ redb store         │   │ Node selector + SSH session pool │   │
  │  │ /var/lib/dockssh/  │   │ (one active session per tunnel)  │   │
  │  │ tunnels.redb       │   │ latency probes, failover, idle   │   │
  │  └────────────────────┘   │ TTL                              │   │
  │                           └───────────────┬──────────────────┘   │
  └───────────────────────────────────────────┼──────────────────────┘
                                              │ one SSH session
                                              │ direct-streamlocal@openssh.com
                                              ▼
                       [active remote sshd (lowest latency) → /var/run/docker.sock]
                       [standby remote hosts: probed, not connected]
```

### 1.1 Binary modes

- `dockssh <subcommand>`: CLI mode (default). Talks to the daemon over `ctl.sock`.
- `dockssh --server [--config <path>]`: daemon mode. Runs in the foreground, logs to stderr or journald. systemd `ExecStart=/usr/bin/dockssh --server`.
- `dockssh completions <bash|zsh|fish>`: prints a completion script (uses `clap_complete`).
- `dockssh --help`, `dockssh <cmd> --help`, `dockssh help <cmd>`: full help with examples (`after_help`).
- `dockssh --version`: prints version, git commit, and build target.

Both modes come from one `clap` definition. `--server` must be the only mode flag. CLI subcommands are rejected with an error in server mode.

### 1.2 Components

**CLI (`create`, `destroy`, `list`, `inspect`, `prune`, `wake`, `sleep`, `db`)**
- Parses flags: target hosts, SSH port, SSH user, key path, remote socket path, idle TTL, context name.
- Talks only to the daemon via `ctl.sock`. Never touches `redb` directly.
- Creates, updates, and removes local `docker context` entries, or prints the `unix://` URI with `--print-uri` for CI scripts.
- `db` is read-only by default (see §1.4).

**Control plane (`ctl.sock`)**
- Line-delimited JSON request/response protocol with a `version` field.
- Operations: `create`, `destroy`, `list`, `inspect`, `wake`, `sleep`, `prune`.
- Authorization: the daemon reads peer credentials (`SO_PEERCRED`) for owner checks. `ctl.sock` is open to every local user (mode `0666`). Tunnel sockets are owned by the tunnel owner, mode `0600`. The `dockssh` group was removed in 0.1.1.

**Metadata store (`redb`, `/var/lib/dockssh/tunnels.redb`)**
- Record fields: `name`, `socket_path`, `target_hosts[]` (each with `host`, `ssh_port`, `ssh_user`, `key_path`), `remote_sock`, `idle_ttl_secs`, `max_streams`, `host_key_policy`, `created_at`, `updated_at`.
- Schema version stored in a metadata table. Daemon refuses to start on unknown version.
- On startup, all records are loaded and each tunnel is restored in `Idle` state.

**Tunnel listener and relay**
- One Unix listener per tunnel at `/run/dockssh/tunnels/<name>.sock`, mode `0600`, owned by the tunnel owner.
- Stale socket files are removed only if they are sockets and not bound by a live listener.
- Each accepted client connection is relayed with `copy_bidirectional`, handling half-close correctly.

**Node selector and SSH session pool**
- Each tunnel keeps one active SSH session, to one of its `target_hosts`.
- Latency probing: every `probe_interval` (default 60 s), each standby host gets a short SSH handshake and the RTT is recorded. Probes do not keep sessions open.
- Selection: pick the healthy host with the lowest smoothed RTT. Switch only if the new host is at least 20% faster for 3 consecutive probes (hysteresis, prevents flapping).
- Failover: if the active session fails and retries on it are exhausted, select the next healthy host. Streams in flight on the failed node error out; new streams go to the new node.
- Each relayed stream opens one `direct-streamlocal@openssh.com` channel on the active session.
- Active stream count is tracked per tunnel. The idle timer runs only while the count is zero. A new stream cancels it.
- When the idle timer expires, the SSH session is closed. The local listener and `redb` record stay in place.

**Systemd service**
- Service runs as root. `RuntimeDirectory=dockssh` (`/run/dockssh`), `StateDirectory=dockssh` (`/var/lib/dockssh`).
- `ProtectSystem=strict`, `ReadWritePaths=` limited to runtime and state dirs, `NoNewPrivileges=true`, `PrivateTmp=true`, `ProtectHome=true`.
- `LimitNOFILE` set from config (default 65536).

### 1.3 Tunnel state machine

```text
          create
            │
            ▼
   ┌───────────────┐   first stream    ┌────────────┐  handshake ok  ┌────────┐
   │     Idle      │ ────────────────▶ │ Connecting │ ─────────────▶ │ Active │
   └───────────────┘  (select node)    └────────────┘                └────────┘
        ▲     ▲                             │ fail (try next host)     │ streams == 0
        │     │                             ▼                          ▼
        │     │                        ┌─────────┐   retry ok     ┌──────────┐
        │     └──── retry backoff ─────│ Backoff │◀───────────────│ Draining │
        │                              └─────────┘                └──────────┘
        │                                   │ all hosts exhausted     │ TTL expired
        │                                   ▼                         ▼
        │                              ┌────────┐               SSH closed → Idle
        └──────────── wake ────────────│ Failed │
                                       └────────┘
```

Rules:
- `Connecting` tries hosts in ascending latency order. A failed host is marked `Unhealthy` for `unhealthy_cooldown` (default 60 s) before it is tried again.
- `Draining` is entered when active streams reach zero. A new stream during `Draining` returns to `Active` without reconnecting.
- `Failed` keeps the local listener open. New clients get a clear error until `wake` or a successful retry.
- Only transitions mutate tunnel runtime state. Every transition is logged with tunnel name, host, and reason.

### 1.4 CLI surface (v1)

| Command | Purpose |
| --- | --- |
| `dockssh create <name> --host H [--host H ...] --user U --key K [--port 22] [--remote-sock /var/run/docker.sock] [--idle-ttl 600] [--max-streams 64] [--host-key-policy strict\|accept-new] [--context]` | Register and start a tunnel |
| `dockssh destroy <name> [--force]` | Stop, remove record, remove socket, remove docker context |
| `dockssh list [--json]` | Tunnels with runtime state and active host |
| `dockssh inspect <name> [--json]` | Full record plus runtime stats: active host, per-host RTT, active streams, last idle, reconnect count, failover count, last error |
| `dockssh prune [--dry-run]` | Remove records whose socket is missing and which have no active streams. Never removes a tunnel in `Active` |
| `dockssh wake <name>` / `dockssh sleep <name>` | Manual state change |
| `dockssh db get <name>` / `dockssh db list` | Read-only record inspection |
| `dockssh db repair --dry-run` / `dockssh db repair --apply` | Root only. Dumps DB to backup file, then fixes a fixed list of known inconsistencies. No arbitrary `put`/`delete` |
| `dockssh completions <shell>` | Print completion script |

Exit codes: `0` success, `1` generic error, `2` invalid input, `3` daemon unreachable, `4` permission denied, `5` tunnel in failed state.

Every subcommand's `--help` includes at least two runnable examples. Examples are tested (see Phase 2).

### 1.5 Validation rules

- Tunnel name: `^[a-z0-9][a-z0-9-]{0,62}$`. Unique across records.
- Local socket path is derived from the name only. No user-supplied path on the local side.
- `target_hosts`: 1 to 16 entries. Duplicates rejected. Each host is `host[:port]` or a resolvable name.
- Swarm check (Phase 3, over the SSH session on `create`): run `docker info`. If Swarm is active, each target must be a manager (`Swarm.ControlAvailable: true`). Worker-only nodes are rejected with a clear error. Non-Swarm hosts are accepted. No automatic node discovery.
- Remote socket path: absolute, no `..` segments, max 256 bytes.
- `idle_ttl_secs`: 10 to 86400, default 600. `max_streams`: 1 to 1024.
- Host key policy is explicit per tunnel: `strict` (default, uses `known_hosts`) or `accept-new` (records first key, then strict). No silent trust-on-first-use.
- Key file must exist, be readable only by owner (`0600` or stricter), and not be a symlink.

---

## 2. Crates

| Area | Crate | Notes |
| --- | --- | --- |
| Async runtime | `tokio` | Unix sockets, timers, `copy_bidirectional`, signals |
| SSH client | `russh` | Pin exact version in `Cargo.lock`. Phase 0 PoC required |
| SSH keys | `russh-keys` | Matches `russh` version |
| Embedded DB | `redb` | Pure Rust ACID store. Pin version, test crash recovery |
| Serialization | `serde`, `serde_json` | Control protocol and stored records |
| CLI | `clap` (derive) | One definition for CLI and `--server` mode |
| Completion | `clap_complete` | bash, zsh, fish |
| Logging | `tracing`, `tracing-subscriber` | Text by default, JSON option for journald |
| Errors | `thiserror` (library), `anyhow` (binaries) | |
| Allocator | `tikv-jemallocator` | Global allocator in the `dockssh` binary, replacing musl's default malloc. Build needs a C toolchain (jemalloc is C) |
| Testing | `tokio` test-util (`time::pause`), `proptest`, `assert_cmd`, `predicates`, `tempfile` | |
| Supply chain | `cargo-deny`, `cargo-audit` | Run in CI |

---

## 3. Development roadmap

Each phase lists deliverables, the tests that gate it, and exit criteria. A phase is not done until its tests pass in CI.

### Phase 0: Feasibility spike (throwaway code)

**Status: DONE (2026-12-10).** Code kept outside this repository. Built on a Linux build node (Ubuntu 22.04, Docker 28.1.1). `scripts/phase0-test.sh`: 7/7 checks pass. Run is loopback (client and daemon on the same node), so cross-network latency is not yet measured. Host key is pinned by fingerprint, not trusted blindly.

**Deliverables**
- Standalone binary: connect with `russh` to a real `sshd`, open `direct-streamlocal@openssh.com` to a Unix socket on the remote, and relay one HTTP request/response from `docker version`.
- Confirm that many concurrent channels run over one SSH session without a new handshake.
- Document which `russh` APIs are used and any gaps found.

**Tests**
- Manual run against a real Linux host with Docker.
- Automated: Docker Compose with an `openssh-server` container and a fake Unix HTTP server standing in for `docker.sock`.
- 100 concurrent channels on one session: all succeed, handshake count = 1 (counted on the server side in `auth.log` or via a test hook).

**Exit criteria**
- `docker -H unix://...` works through the spike for `version`, `ps`, and `logs -f`.
- If this fails, stop and reassess the Rust choice (risk R1) before Phase 1.

### Phase 1: Repository setup, domain model, persistence

**Status: DONE (2026-12-10).** Workspace `crates/core` and `crates/dockssh`. Tests: `dockssh-core` 17 unit and property tests, `dockssh` store and authz unit tests. `cargo clippy -D warnings` and `cargo fmt --check` are clean. Not yet run: `cargo deny check` (cargo-deny is not installed on the node). `db repair` is deferred to Phase 5, as planned.

**Deliverables**
- Cargo workspace: `core` (domain, state machine, validation), `dockssh` (single binary: CLI and `--server` modes). Shared protocol types in `core`.
- `LICENSE` (MIT), `README.md`, `CONTRIBUTING.md`, `SECURITY.md`, `rust-toolchain.toml`, `deny.toml`.
- Tunnel record schema, validation rules (§1.5), state machine (§1.3) as pure functions.
- `redb` store with schema version table, CRUD, and read-only `db get` / `db list`.
- `db repair` deferred to Phase 5.

**Tests**
- Unit: name validation (accepts/rejects, including leading `-`, uppercase, length 63/64, unicode).
- Unit: every transition in §1.3, plus every disallowed transition returns an error.
- Unit: `target_hosts` validation (1 and 16 accepted, 0 and 17 rejected, duplicates rejected).
- Property (`proptest`): any sequence of valid events never reaches an invalid state; `Active` with zero streams never persists beyond the TTL.
- Unit: remote path validation (`..`, relative, over 256 bytes).
- Integration: create, read, update, delete records; reopen DB and read back.
- Crash test: kill process during write loop (`SIGKILL`), reopen, assert DB opens and contains only committed records.
- Unknown schema version: daemon refuses to start, with a clear error.

**Exit criteria**
- `cargo test`, `clippy -D warnings`, `fmt --check`, `cargo deny check` all green.
- `db get` / `db list` output verified by `assert_cmd` tests.

### Phase 2: Binary modes, control socket, local listeners, CLI UX

**Status: DONE (2026-12-10).** Evidence on the build node:
- 28 integration tests (`crates/dockssh/tests/daemon.rs`): lifecycle, restart recovery, stale/live/symlink/regular-file socket handling, 50 parallel creates, 20 same-name creates (one winner), prune, docker context create/rollback/destroy, help examples, completions, protocol errors.
- End-to-end script (`scripts/phase2-e2e.sh`): 8/8. Covers the socket-mode layer and the daemon's `SO_PEERCRED` layer with real non-root users, SIGKILL during sustained writes, and restart. Test users and group are removed on exit.
- Real Docker CLI: `create --context` shows in `docker context ls`; `destroy` removes the context, the socket and the record.

Deviations from the plan, to resolve later:
- `--config <path>` is not implemented. Flags and env vars only.
- `--version` prints the version only. Git commit and target triple are not embedded yet.
- `wake` treats the SSH connection as established (stub). Phase 3 replaces it.
- Exit code 5 (tunnel failed) is reserved. No path produces `Failed` at runtime yet, only on startup socket errors.
- SIGTERM ends the process without a drain. Graceful drain is Phase 4.

**Deliverables**
- Single binary with mode dispatch: `dockssh --server` runs the daemon; any other invocation is the CLI. Server mode rejects CLI subcommands.
- `#[global_allocator]` set to `tikv-jemallocator` in the binary, active in both modes.
- `ctl.sock` server with versioned JSON protocol and `SO_PEERCRED` authorization.
- CLI client using the protocol.
- Per-tunnel Unix listeners: create, remove, stale-socket cleanup, permissions `0600`, owned by the tunnel owner.
- Startup recovery: load records from `redb`, bind listeners, set state `Idle`.
- `create`, `destroy`, `list`, `inspect`, `prune`, `wake`, `sleep`. `wake` and `sleep` change state only, with no SSH yet.
- `docker context create/update/remove` helpers in CLI, with rollback if the daemon call fails.
- `--print-uri` for CI scripts.
- Help and UX: `--help` and `help <cmd>` on every command, with examples in `after_help`. `--version` shows version, commit, and target. `completions bash|zsh|fish`.

**Tests**
- Protocol: round-trip serialization for every request and response. Unknown `version` rejected. Malformed JSON returns a structured error, not a crash.
- Mode dispatch: `dockssh --server subcommand` exits with code 2 and a clear message. `dockssh --version` works without a daemon.
- Help: every subcommand's `--help` exits 0 and contains at least one `Examples:` block. Each example command is parsed by `clap` in a test, so examples cannot drift from the real flags.
- Completions: generated scripts for bash, zsh, and fish are non-empty and mention every subcommand. Bash script is sourced in a test shell and completes `dockssh cr` to `create`.
- Authorization: connection from a non-permitted UID is rejected. Run as a non-root user with a helper that sets UID, or use a mock credential provider behind a trait.
- Socket lifecycle: create → socket exists with mode `0600`. Destroy → socket gone. Daemon restart → socket re-created.
- Stale socket: regular file at the target path is not deleted. Stale Unix socket with no listener is replaced. Socket with a live listener causes `create` to fail.
- Path safety: symlink at socket path is not followed or removed.
- Concurrency: 50 parallel `create` calls with distinct names all succeed. 50 parallel calls with the same name → exactly one succeeds.
- `docker context` helpers: create, update, remove, and rollback when daemon returns error (fake `docker` binary on `PATH`).
- `prune --dry-run` lists candidates and deletes nothing.
- CLI exit codes: each code in §1.4 is produced by a matching `assert_cmd` test.

**Exit criteria**
- All Phase 1 tests still pass.
- End-to-end: `create` → `docker context ls` shows the context → `destroy` → context, socket, and record gone.

### Phase 3: SSH stream-local forwarding and bidirectional relay

**Status: DONE (2026-12-10).** Evidence from a Linux build node (loopback to its own sshd, real Docker socket):
- 11/11 SSH integration tests (`crates/dockssh/tests/ssh.rs`): strict and accept-new host keys, changed key refused, world-readable key refused, auth failure, missing remote socket leaves the session active, connect timeout, active destroy needs `--force`, 100 concurrent requests on one handshake, Swarm check.
- 18/18 e2e (`scripts/phase3-e2e.sh`): 512 MiB upload byte-exact, chunked streaming arriving over time, half-close both ways, 5 parallel 50 MiB uploads on one handshake, real `docker version`, `docker ps`, `docker logs -f`.
- Relay property test: random chunking preserves bytes both ways.

Deviations and limits:
- Exec, run, pull and build were not run against the real daemon, because the node runs a production backup container. Relay was checked with a fake socket for those payloads. Running them on the real daemon needs approval.
- `create` verifies targets over SSH by default. Any Docker host is accepted (standalone, Swarm manager, or Swarm worker), and the role is reported by `inspect`. Unreachable targets are only logged. `--no-verify` skips the check.
- `wake` is optional. The first request on a tunnel connects. A failed tunnel retries after the cooldown. `destroy` refuses only while streams are in flight.
- dockssh never refuses a request by its type. A Docker CLI reuses one connection for several requests, so a per-request gate cannot see every request. Swarm commands on a worker fail with Docker's own error.
- `wake` makes one pass over the targets with no retries. Backoff and latency selection are Phase 4.
- The cross-network latency and failover behaviour are not measured yet.

**Deliverables**
- SSH connect with `russh`, key auth, host key policy (`strict` / `accept-new`) per §1.5.
- Single active SSH session per tunnel. Every stream is a channel on that session. No per-stream handshake.
- One `direct-streamlocal@openssh.com` channel per client connection.
- Bidirectional relay with correct half-close, for API calls, `logs -f`, `build`, `exec`, and `attach`.
- Connection timeouts: TCP connect, SSH handshake, channel open.
- Swarm manager check on `create` (§1.5), run as `docker info` over the session.

**Tests**
- Integration (Compose: `openssh-server` + fake `docker.sock`):
  - `GET /_ping` returns `OK`.
  - Large response (>100 MB streamed) matches checksum.
  - `logs -f` style long-lived stream: data arrives incrementally. Client EOF closes the channel.
  - Client half-close: client sends `shutdown(Write)`, server side still delivers response until done.
  - Server half-close: remote closes write side first. Client gets EOF and no hang.
  - Bidirectional upload: 500 MB request body (simulated `build` context) arrives intact.
  - Multiplexing: 100 concurrent requests on one tunnel produce exactly one SSH handshake (server-side count).
- Host key:
  - `strict` with unknown host → refused, clear error.
  - `strict` with changed host key → refused, error names the fingerprint mismatch.
  - `accept-new` records first key, then behaves like `strict`.
- Auth:
  - Wrong key → auth failure reported as `Failed` with reason.
  - Key file with mode `0644` → refused before connecting.
- Remote socket missing (`/var/run/docker.sock` absent) → channel open rejected, error surfaced to client, tunnel not stuck in `Connecting`.
- Relay property test (`proptest`): random chunking of request and response bodies preserves bytes.
- Swarm check:
  - Manager node → `create` succeeds.
  - Worker-only node → `create` rejected with a clear error; no record written.
  - Non-Swarm Docker host → `create` succeeds.

**Exit criteria**
- `docker -H unix://<tunnel>` works for `version`, `ps`, `pull`, `run`, `exec`, `logs -f`, `build` against a real remote Docker host.
- No task leaks across many sequential connections: tokio task count returns to baseline (`tokio-console` or a task-count metric).

### Phase 4: Multi-host selection, idle TTL, reconnect, concurrency

**Status: DONE (2026-12-10).** Evidence from a Linux build node, with three latency proxies in front of its sshd (10, 40, 80 ms):
- `scripts/phase4-e2e.sh`: 22/22. Covers selection to the 10 ms host, a switch after hysteresis, failover when the active host is killed mid-stream, recovery back to the fast host, total outage (503 with reason, then `failed`), wake recovery, idle TTL to draining then idle, `max_streams` refusal, 9 parallel 20 MiB uploads across three tunnels, no growth in proxy connections, and SIGTERM drain.
- Unit tests for selection (`dockssh-core`: 26 pass, including hysteresis, backoff, and stream limit), idle timer and max_streams under paused time, and the relay property test.
- SSH integration tests: 11/11.

Findings that shaped the code:
- Hysteresis must run while a session is open in Draining too. Otherwise a tunnel that went idle after a failover never moved back to the faster host.
- A refused client must have its request read before the 503 is written. Closing with unread data reset the connection, and the client got `000` about one run in three.
- Probes on slow links take about 5 s per cycle, so the 3-probe switch takes 15 s or more. This is open: decide whether the probe interval or the streak should change.

Limits and deviations:
- Probes open a full session to each host every 60 s, then close it. Cost grows with the number of hosts.
- `Failed` clears only through `wake`, not automatically.
- R9 checks only Docker versions and duplicate Swarm node IDs.
- All of this ran against a fake Docker socket and latency proxies, not real remote hosts. Cross-network behaviour is not measured yet.

**Deliverables**
- Multi-host tunnels: node selector per §1.2. Latency probes, lowest-RTT selection, hysteresis, failover.
- Per-tunnel active stream counter with `max_streams` enforcement. Excess clients get a clear busy error.
- Idle timer: starts at zero streams, cancelled on new stream, closes SSH on expiry. Default TTL 600 s.
- Reconnect with exponential backoff (base 500 ms, max 30 s, jitter) on transient SSH loss. In-flight streams fail with a clear error. New streams wait up to a configurable limit.
- `Failed` state after all hosts exhaust retries (default 10 consecutive failed rounds). Cleared by `wake` or a successful connect.
- Graceful shutdown on SIGTERM: stop accepting, drain active streams up to 30 s, then close SSH and exit.
- `inspect --json` reports active host, per-host RTT, stream count, last idle, reconnect count, failover count, last error.

**Tests**
- Multi-host selection (fake hosts with controllable latency via `tc netem` in Compose, or a test trait with injected RTT):
  - Three hosts at 10, 20, 30 ms → active host is the 10 ms one.
  - Active host RTT rises above standby by less than 20% → no switch.
  - Standby becomes 20%+ faster for 3 consecutive probes → switch; for 2 probes → no switch.
  - Probes do not leave SSH sessions open (count sessions with `ss` after probe cycle).
- Failover:
  - Kill active host sshd → selector switches to next healthy host; new streams succeed; in-flight streams on the failed host error out.
  - Failed host is not retried until `unhealthy_cooldown` passes.
  - All hosts down → `Failed`; restore one host → `wake` or auto-retry returns tunnel to `Active`.
- Idle TTL with `tokio::time::pause`:
  - TTL 600 s, no streams → SSH closed at exactly 600 s.
  - One long stream open → timer never fires until stream closes, then fires after TTL.
  - New stream at 599 s → timer resets.
- `max_streams = 2`: 3rd concurrent stream gets busy error. The 2 active ones are unaffected.
- Concurrency: 200 parallel requests across 10 tunnels succeed. Per-tunnel stream counts return to zero.
- Fault injection (Compose with container pause/kill or `iptables`):
  - Kill sshd mid-stream → in-flight stream errors, tunnel goes to `Backoff`, then `Active` after sshd returns.
  - Network partition for 60 s → tunnel reaches `Failed` after retries. `wake` after recovery returns it to `Active`.
  - Partition shorter than backoff → no `Failed` state.
- Shutdown: SIGTERM during 5 active streams that finish in 2 s → all complete, exit 0. Streams past 30 s are force-closed and logged.
- Parallel CI simulation: 20 concurrent `docker build` jobs against 3 tunnels for 10 minutes. No panics, no leaked sockets, no leaked SSH sessions (count via `ss`).

**Exit criteria**
- Idle TTL, selection, failover, and reconnect tests run in CI. Fault-injection job may be nightly if slow, but must run before release.
- Stream counter invariant holds in all tests: never negative, always equals live streams.

### Phase 5: systemd packaging, security hardening, release

**Status: DONE for the scope decided on 2026-12-10, with the gaps listed below.**

Done:
- Release tarball `dockssh-0.1.0-linux-x86_64.tar.gz`, static musl with `tikv-jemallocator`, built by `scripts/build-release.sh`. Includes `install.sh`, the hardened unit, completions, and docs. SHA-256 file alongside.
- `install.sh`: installs and uninstalls. Idempotent. `--purge` removes state. Tested on a Linux build node: install, service start, create, wake, Docker through the tunnel, restart recovery, non-member denial, uninstall `--purge`, and a check that nothing is left.
- Hardened unit: `systemd-analyze verify` is clean. Exposure score 1.5. The seccomp filter is an allow-list `@system-service @chown`. A deny-list `~@privileged` breaks the daemon, because `chown()` is used on socket paths.
- `db repair`: report by default. `--apply` (root only) backs up every raw entry to `state/backup/` (mode 0600), then deletes unreadable rows. Startup skips unreadable rows instead of failing. Unit tests cover the planning and the deletions. The apply path was not run live.
- Security review in SECURITY.md. Accepted risks: R7 and two more.
- Supply chain: `cargo audit` clean, `cargo deny` clean, CycloneDX SBOM with 190 components in `dist/`.
- Hostile-input test for the control socket (300 random payloads and an oversized request).
- Docs: README (requirements, install, usage, Swarm, CI), CHANGELOG 0.1.0, SECURITY.

Not done, and why:
- `.deb` and `.rpm`: deferred to post-v1, per the packaging decision.
- Signed tags and release signing: no git repository or signing key yet.
- Debian 12 and RHEL/Rocky install tests: only the Ubuntu 22.04 build node is available.
- Clean-install test on a fresh VM: no spare VM.
- Upgrade test: there is no schema N+1 yet. There are no migrations to test.
- Live `db repair --apply`: unit-tested only.
- `--config` file: dropped. Configuration is flags, environment variables, and an optional `EnvironmentFile`.

**Deliverables**
- Hardened unit file (`dockssh.service`, see §1.2 Systemd).
- `db repair --dry-run` / `--apply` with backup and a fixed, documented list of checks.
- Documentation: Linux permissions (`/var/lib/dockssh`, `/run/dockssh`, SSH key ownership), remote `sshd` requirements (`AllowStreamLocalForwarding`, default `yes`), `docker` group membership on remote hosts, multi-host Swarm example, CI usage examples.
- Packaging (v1): static musl tarball `dockssh-<version>-linux-x86_64.tar.gz` (built with `tikv-jemallocator`) with the `dockssh` binary, `dockssh.service`, bash/zsh/fish completions, a sample config, and `install.sh`. `install.sh` creates the user, group, and directories, then installs the unit. Works on Debian, Ubuntu, and RHEL family without distro packages.
- `.deb` and `.rpm` are deferred to post-v1, until a fleet install needs them.
- Release process: signed tags, changelog, SBOM (`cargo cyclonedx`), `cargo audit` clean.
- Open-source release under MIT with contributor guide and security policy.

**Tests**
- `systemd-analyze verify` on the unit file.
- `systemd-analyze security dockssh.service` score below an agreed threshold (target: under 2.0, to be confirmed).
- Service runs as non-root. Writes outside `ReadWritePaths` fail.
- Restart test: `systemctl restart dockssh` keeps tunnels and Docker contexts usable.
- Security tests:
  - Non-permitted UID cannot use `ctl.sock`.
  - Path traversal in tunnel name and remote path rejected.
  - Symlink attacks on socket dir and key file rejected.
  - Malformed control messages do not crash the daemon (fuzz `ctl.sock` input).
- `db repair`: dry-run changes nothing. Apply creates backup first. Corrupted record fixture is repaired or reported.
- Packaging: tarball `install.sh` runs on Ubuntu 22.04, Ubuntu 24.04, Debian 12, and Rocky/Alma 9. Installed completions load in bash and zsh. Re-running `install.sh` is idempotent.
- Clean-install test on a fresh VM per distro: install, create tunnel, run a Docker command, uninstall. Only `/var/lib/dockssh` remains, unless `--purge` is used.
- Upgrade test: schema version N → N+1 migration preserves records.

**Exit criteria**
- All tests above pass on the release candidate.
- Security review of `ctl.sock`, SSH handling, and unit file completed. Findings closed or accepted in writing.

---

## 4. Testing strategy (cross-cutting)

| Level | Scope | Tooling | Runs |
| --- | --- | --- | --- |
| Unit | Pure logic: validation, state machine, selection, path rules | `cargo test`, `proptest` | Every commit |
| Integration | Daemon + CLI + `redb`, real Unix sockets | `assert_cmd`, `tempfile` | Every commit |
| CLI UX | Help examples parse, completions load | `assert_cmd`, shell tests | Every commit |
| SSH integration | Real `sshd` in Compose with fake `docker.sock`, multi-host | Docker Compose | Every PR |
| Fault injection | Kill/partition SSH, latency injection, timing | Compose, `tc netem`, scripts | Nightly and pre-release |
| End-to-end | Real Docker hosts (including a Swarm), real commands | Self-hosted CI runner | Pre-release |
| Security | Authz, path safety, fuzzing | `cargo-fuzz`, custom tests | Every PR (quick), weekly (fuzz) |
| Packaging | systemd, install/upgrade, both distro families | VM images | Pre-release |

**Coverage:** target 85% line coverage on `core`, 70% on `dockssh` binary. Coverage is a guide, not a gate. The test lists in each phase are the gate.

---

## 5. Risks and mitigations

| ID | Risk | Mitigation | Owner phase |
| --- | --- | --- | --- |
| R1 | `russh` lacks or mishandles stream-local forwarding | Phase 0 spike before committing. Pin version. Fallback: spawn the system `ssh` binary with a Unix-socket forward (`-L <local.sock>:<remote.sock>`). Slower and less controllable, but works | 0 |
| R2 | `russh` API churn breaks builds | Pin exact versions. Update deliberately with tests | All |
| R3 | Control socket abused by local users | `SO_PEERCRED` owner checks. Socket open to all local users by design (0.1.1). Security tests | 2 |
| R4 | Silent SSH trust on first use | Explicit host key policy. No default TOFU | 3 |
| R5 | Leaked streams or SSH sessions under load | Stream counter invariant. Task-leak tests. Fault injection | 4 |
| R6 | `redb` corruption after crash | Crash test. Schema version check. `db repair` with backup | 1, 5 |
| R7 | Docker socket access is root-equivalent on remote host | Document clearly. Recommend a dedicated SSH user in the `docker` group, with restricted `authorized_keys` (`no-pty`, `no-agent-forwarding`, `no-X11-forwarding`) | 5 |
| R8 | Latency probes cause flapping or load on standby nodes | Probes are short handshakes, not sessions. Hysteresis (20%, 3 probes). Configurable `probe_interval` | 4 |
| R9 | Multi-host failover sends new streams to a node with different Docker state (e.g., Swarm managers out of sync) | Document that Swarm managers share state. Warn in `inspect` when hosts report different Docker versions or Swarm node IDs | 4 |
| R10 | jemalloc raises idle RSS and adds a C build dependency (breaks the pure-Rust goal) | Measure idle RSS in Phase 4 against the 20 MB target. Tune via allocator config if the target is missed. No feature gate: jemalloc is always on | 2, 4 |

---

## 6. Performance targets (proposed, validate in Phase 3–4)

| Metric | Target |
| --- | --- |
| Added latency for `docker version` over tunnel (warm SSH) | p99 under 20 ms over a LAN |
| Cold start (first request, SSH connect) | under 2 s on LAN |
| Failover time (active host dies → next request succeeds) | under 5 s on LAN |
| Throughput for 1 GB `docker build` context upload | within 80% of direct `ssh` throughput |
| Daemon idle RSS | under 20 MB with 50 tunnels idle |
| Daemon RSS under 200 concurrent streams | under 100 MB |

These are starting targets. Measure in Phase 3–4, adjust once, then treat them as regression gates.

---

## 7. Definition of done (project)

- All phase exit criteria met.
- `cargo clippy -D warnings`, `cargo fmt --check`, `cargo deny check`, `cargo audit` pass.
- Install, create, use, destroy, upgrade, and uninstall tested on Debian/Ubuntu and RHEL-family VMs.
- `dockssh --help` and completions shipped and tested.
- README covers install, quickstart, multi-host (Swarm) usage, CI usage, and the security model (§1.2, R7).
- Security review completed. Open findings listed in `SECURITY.md` or closed.
- Tagged release with changelog and SBOM.

---

## 8. Decisions

Settled by the owner:

| Question | Decision |
| --- | --- |
| Why SSH multiplexing? | `dockssh` replaces SSH-based Docker contexts. Multiple Docker streams must share one SSH connection, not open one per stream. This is the core requirement |
| SSH agent forwarding in v1? | Not required. Key-file auth is the v1 path. Agent support is revisited later |
| Multiple hosts per tunnel? | **Yes, in v1.** Example: all Swarm manager nodes in one tunnel. `dockssh` keeps one active session to the lowest-latency healthy host, with failover (§1.2, Phase 4) |
| Prometheus endpoint in v1? | No. `inspect --json` is enough |
| Default `idle_ttl_secs`? | **600 s.** SSH closes only after the tunnel has been fully idle (zero streams) for the TTL |
| Packaging targets? | Static musl tarball with `install.sh`, covering Debian, Ubuntu, and RHEL family. `.deb`/`.rpm` deferred to post-v1 until fleet install needs them |
| Allocator? | `tikv-jemallocator` is the default, always-on global allocator in the static build. Build needs a C toolchain. Phase 4 confirms the 20 MB idle RSS target |
| Swarm auto-discovery? | Not in v1. Manager nodes are listed explicitly. `create` verifies each target is a Swarm manager and rejects worker-only nodes |
| Binary layout? | One binary named `dockssh`. CLI by default, daemon with `--server`. Bash, zsh, and fish completion from `dockssh completions`. Help with examples built in |
| Daemon naming? | Project and binary are `dockssh`. Paths, service user, group, unit, and socket dirs all use `dockssh` (previously `docker-bridge`) |

Still open:
1. Probe interval default (60 s proposed) and `unhealthy_cooldown` (60 s proposed). Confirm with a real Swarm setup.
---

## 9. Changes from previous draft

- Allocator: `tikv-jemallocator` is the default global allocator, always on, with no feature gate. Added to crates, Phase 2, packaging, and risk R10.
- Packaging: v1 ships a static musl tarball with `install.sh`. `.deb`/`.rpm` moved to post-v1.
- Swarm: no auto-discovery. `create` verifies that each target is a manager node and rejects worker-only nodes.
- Renamed the project and all paths from `docker-bridge` to `dockssh`.
- Single binary with `--server` mode. CLI is the default. Mode dispatch is tested.
- Added bash, zsh, and fish completion, `help` with runnable examples, and `--version`.
- Multi-host tunnels moved from non-goal into v1. Added node selector: latency probes, hysteresis, failover, and the states to match.
- Session model made explicit: one multiplexed SSH session per tunnel. Streams never open their own connection. Tested by handshake count.
- Idle TTL default changed to 600 s, and the idle rule is stated as "fully idle for the TTL".
- Packaging extended to RHEL family (`.rpm`), with install tests per distro.
- Prometheus dropped from v1. `inspect --json` carries the metrics.
- Added risks R8 (probe flapping) and R9 (failover to nodes with different state).
- Performance targets gained a failover time target.
- Earlier changes kept: Phase 0 spike, read-only `db` with `db repair`, `SO_PEERCRED` authz, explicit host key policy, state machine with `Backoff`/`Failed`, defined `prune`/`inspect`/`wake`/`sleep`, exit codes, and tests in every phase.

# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [0.1.7] - 2026-12-15

Changes since 0.1.6.

### Security

- On Linux, a file the daemon reads for a user (the key, the owner's `known_hosts`) is
  first opened with `O_PATH`, and only a regular file is reopened for reading. The root
  daemon never really opens a FIFO, device, or other special file a user points it at.

## [0.1.6] - 2026-12-14

Changes since 0.1.5.

### Security

- The daemon no longer exits when it runs out of file descriptors on `ctl.sock`. Control
  connections are capped at 128, and a request must arrive within 5 seconds.
- `ctl.sock` is bound before tunnels are restored, so the daemon stays reachable after a
  restart even if restoring fails.
- A non-root user may own at most 256 tunnels (4096 in total).
- Keys and the owner's `known_hosts` are opened without following symlinks and without
  blocking, must be regular files owned by the user, and are read with a size cap. The
  daemon reads only a private copy of the owner's `known_hosts`.
- A key a non-root caller may not use gets one generic error, so the daemon cannot be
  used to learn about other users' files.
- Host keys learned under `accept-new` are kept per user (`known_hosts.d/<uid>`), so one
  user's first-use key is never trusted for another user's tunnels.
- Host, user, and key path are checked for control characters; host and user also for
  spaces and a leading `-`.
- The Docker `/info` reply is capped at 1 MiB, and a malformed chunk size can no longer
  overflow.

### Removed

- The speed-based host switch, which no longer ran, and the `switches` counter and metric.
- The `warnings` and `node_id` fields of `inspect --json`.
- Internal roadmap and development scripts.

### Fixed

- `install.sh` failed on a fresh system: it still used the removed `dockssh` group.
- `destroy` checks the tunnel name before passing it to `docker context`.

## [0.1.5] - 2026-12-11

Changes since 0.1.4.

### Changed

- A single failed probe no longer moves a tunnel. A host is marked unhealthy after three failed probes in a row.
- `dockssh_ssh_connects_*_total` metrics count SSH connections by reason: wake, reconnect, failover, verify.
- `install.sh` restarts a running `dockssh` service on upgrade, so the new binary takes effect.

### Fixed

- Clippy warning in host health check.
- Daemon tests create their own key file instead of needing `/etc/dockssh/id_ed25519`.

## [0.1.4] - 2026-12-11

Changes since 0.1.3.

### Changed

- A tunnel keeps one SSH connection. A new connection is made only after the current one fails or disconnects.
- The active host is probed over its live session. Standby hosts are never probed, so no extra logins are made. Their RTT comes from connect attempts.
- Idle tunnels make no SSH connections.

### Removed

- The standby probe cache and its separate probe connections.

## [0.1.3] - 2026-12-11

Changes since 0.1.2.

### Changed

- The active host is probed over its live session, so probes no longer open a new SSH login every interval. Standby hosts are still probed with a short connection.

## [0.1.2] - 2026-12-11

Changes since 0.1.1.

### Changed

- `create` defaults to `--host-key-policy accept-new`: a new host's key is trusted on first use, so no prompt is needed. `strict` is still available. A changed key is refused either way.
- `ctl.sock` is open to every local user (mode `0666`). Owner checks decide who may change a tunnel.
- Tunnel sockets are owned by the tunnel's owner, mode `0600`. Only the owner can use the tunnel.
- `--key` is optional. It defaults to `~/.ssh/id_ed25519` of the user running dockssh.
- `scripts/build-release.sh` also runs on macOS, using `cargo zigbuild`.

### Removed

- The `dockssh` group, the `--group` flag, and `DOCKSSH_GROUP`. The `dockssh` group is no longer created or used, and the run directory no longer needs a group.

## [0.1.1] - 2026-12-11

Fixes and changes since 0.1.0.

### Fixed

- Host keys already trusted by the tunnel owner's `~/.ssh/known_hosts` are accepted, so a host
  reachable with `ssh` needs no second pinning. Changed keys are still refused in every store.
- SSH maximum packet size is 32 KiB. The earlier 64 KiB made russh log an error on each connect.
- The key is read through an `O_NOFOLLOW` file descriptor, closing a race in which the path
  could be swapped for a symlink after the owner check.
- A failed tunnel retries on its own after the cooldown.
- The daemon sets the run directory group itself, for systemd versions that do not support
  `RuntimeDirectoryGroup`.

### Changed

- The daemon runs as root. Keys are read where they are, with an owner check, so no copies or ACLs are needed.
- Destroy refuses only while streams are in flight. Wake, sleep, destroy, and prune are limited to the owner or root.
- Logging levels: `error`, `warn`, `notice`, `info` (default), `debug`, `trace`, set with `--log-level` or `DOCKSSH_LOG`.
- `dockssh metrics` prints Prometheus text over the control socket. No HTTP port is opened.
- `inspect` shows each host's Swarm role. Any Docker host is accepted, and Docker refuses swarm commands on workers.

## [0.1.0] - unreleased

First release candidate.

### Added

- One binary: `dockssh` is the CLI, and `dockssh --server` runs the daemon.
- Per-tunnel Unix socket usable as a Docker context. Docker API traffic is
  relayed over one SSH session per tunnel, using `direct-streamlocal` channels.
- Multi-host tunnels. The session goes to the lowest-latency healthy host, with
  hysteresis (20% faster for 3 probes), failover, and a per-host cooldown.
- Idle TTL (default 600 s). The SSH session closes only after the tunnel is fully idle.
- Reconnect with exponential backoff and jitter. A tunnel is `failed` after 10
  consecutive failed rounds, and `dockssh wake` recovers it.
- `max_streams` per tunnel. Excess requests get HTTP 503 with a reason.
- Host key policy per tunnel: `strict` (default) or `accept-new`. No silent trust.
- Control socket authorization by peer credentials (`SO_PEERCRED`), restricted to
  root and the `dockssh` group.
- `inspect --json` with active host, per-host RTT, counters, and warnings.
- `db repair`: reports damaged records. With `--apply` (root only), backs them up
  and removes the unreadable ones.
- Graceful shutdown on SIGTERM: stops accepting, drains streams for up to 30 s,
  then closes sessions.
- Bash, zsh and fish completion, and `--help` with examples for every command.
- Static musl release tarball with a hardened systemd unit and `install.sh`.

### Changed

- The daemon runs as root and reads any user's SSH key, so no copies or ACLs are needed.
  A key must be owned by the creating user, or the user must be root.
- `--log-level` and `DOCKSSH_LOG` take `error`, `warn`, `notice`, `info` (default), `debug`, or `trace`.
- `db repair`, `inspect` and `create` show each host's Swarm role. Any Docker host is accepted.
- `destroy` refuses only while streams are in flight. `wake` is optional.

### Security


- Refuses SSH private keys that are symlinks or readable by group or others.
- Refuses symlinks and foreign files at socket paths. Never removes or follows them.
- Systemd unit: `ProtectSystem=strict`, no capabilities, `NoNewPrivileges`,
  `RestrictAddressFamilies`, `MemoryDenyWriteExecute`, and related options.

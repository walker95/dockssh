# Security policy

## Reporting a vulnerability

Please do not open a public issue for security problems. Use GitHub's private vulnerability reporting (Security tab, then Report a vulnerability) on the repository. Include the version, the steps to reproduce, and the impact.

## Security model (summary)

- `ctl.sock` is open to every local user (mode `0666`). Owner checks decide what each
  user may change. The peer credentials (`SO_PEERCRED`) identify the caller.
- Tunnel sockets are owned by the tunnel's owner, with mode `0600`. A symlink or a foreign file at a
  socket path is refused and never removed or followed.
- A forwarded Docker socket is root-equivalent on the remote host. Use a
  dedicated SSH user in the `docker` group, with `authorized_keys` options
  `no-pty,no-agent-forwarding,no-X11-forwarding`.
- Host keys are verified by fingerprint or `known_hosts`. There is no silent
  trust-on-first-use.

## Security review (release candidate 0.1.0)

Scope: control socket, tunnel sockets, SSH handling, state database, systemd unit,
dependencies. Method: code review against the checks below, plus tests that try
each attack. Findings are listed as closed, or accepted with a reason.

| Area | Check | Result |
| --- | --- | --- |
| Control socket | Only root and the `dockssh` group may connect (`SO_PEERCRED`, not just file mode) | Closed in 0.1.0. Tested as a non-member user (exit 4 and 3). Superseded in 0.1.1: the group is removed, owner checks apply |
| Control socket | Malformed, random and oversized input | Closed. 300 random payloads and a 256 KiB request; daemon still serves |
| Control socket | Protocol version mismatch | Closed. Returns `unsupported_version` |
| Tunnel sockets | Symlink, foreign file, or live socket at the path | Closed. Refused, never removed or followed |
| Tunnel sockets | Mode and owner | Closed. `0600`, owned by the tunnel owner (0.1.0 used `0660` and the `dockssh` group) |
| Names and paths | Name, remote path, and `..` checks | Closed. Covered by unit tests and proptest |
| SSH keys | Symlink, group- or world-readable key | Closed. Refused before any network traffic |
| SSH host keys | Silent trust on first use | Closed. `strict` is the default. `accept-new` must be chosen explicitly. A changed key is always refused |
| SSH | Connect, handshake, and channel timeouts | Closed. Tested with an unroutable address |
| Relay | Request bytes, response bytes, and half-close | Closed. Property test and end-to-end test with a 512 MiB upload |
| Database | Unreadable rows | Closed. The daemon starts. `db repair` backs up before it deletes, and is root only |
| Logs | Secrets in logs | Closed. Only fingerprints and paths are logged, never key material |
| systemd unit | Exposure score | Closed. `systemd-analyze security` gives 1.5 |
| Dependencies | Known advisories, licenses, sources | Closed. `cargo audit` clean, `cargo deny` clean, SBOM generated |

Security model update (root daemon):

- The daemon runs as root under systemd. It listens only on a local Unix socket, so
  remote network attackers cannot reach it. Local risks are any local user who can reach
  `ctl.sock`, and bugs in the daemon.
- A tunnel's SSH key must be owned by the uid that created the tunnel, unless that uid
  is root. Ownership is checked at create and at every connect. This stops another local user
  from using root's key through the daemon.
- Capabilities are limited to `CAP_DAC_READ_SEARCH` and `CAP_CHOWN`. The home directory
  is read-only. The sandbox options from the unit still apply.

Accepted risks:

- **R7, root-equivalent Docker socket.** Anyone who can use a tunnel can control
  the remote Docker daemon, which is root-equivalent there. The mitigation is
  operational: use a dedicated SSH user, and restrict its key with
  `from="<dockssh host>",no-pty,no-agent-forwarding,no-X11-forwarding`.
  dockssh does not enforce this.
- **Target names in refusal messages.** A 503 names the SSH target. Clients
  allowed by the control-socket check can see this. Accepted, because they are
  already authorized to use the tunnel.
- **Unencrypted state database.** It holds target hostnames, user names, and key
  paths. It never holds key material. Accepted. Protect it with file permissions
  (`/var/lib/dockssh` is `0700`, owned by root).

Not yet done: release signing. The project has no git repository or signing key
yet, so tags are not signed.

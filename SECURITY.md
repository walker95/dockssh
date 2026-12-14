# Security policy

## Reporting a vulnerability

Please do not open a public issue for security problems. Use GitHub's private
vulnerability reporting (Security tab, then Report a vulnerability) on the repository.
Include the version, the steps to reproduce, and the impact.

## Security model

- The daemon runs as root under systemd and listens only on local Unix sockets. It
  opens no network port, so remote attackers cannot reach it.
- `ctl.sock` is open to every local user (mode `0666`). The caller is identified by its
  peer credentials (`SO_PEERCRED`). Only a tunnel's owner or root may destroy, wake,
  sleep, or prune it. `db repair` is root only.
- Each tunnel socket is owned by the tunnel's owner, mode `0600`. Only the owner can
  use the tunnel. A symlink or a foreign file at a socket path is refused, and is never
  removed or followed.
- A tunnel's SSH key must be owned by the uid that created the tunnel (root may use any
  key), must be a regular file, and must not be readable by group or others. The key is
  opened without following symlinks, and owner and mode are checked on the open file, at
  create and at every connect. Keys are never copied or stored.
- Host keys: a key found in the daemon's `known_hosts`, in the keys the tunnel owner's
  tunnels have learned, or in the owner's `~/.ssh/known_hosts` is trusted. A key that
  changed in any of them is always refused. The default policy, `accept-new`, records an
  unknown key on first use, in a file per user (`known_hosts.d/<uid>`), so one user's
  first-use key never applies to another user's tunnels. That first connection is not
  verified; use `--host-key-policy strict` to refuse unknown keys.
- Files the daemon reads for a user (the key, the owner's `known_hosts`) are opened
  without following symlinks and without blocking, must be regular files owned by that
  user, and are read with a size cap. A key that a non-root caller may not use gets one
  generic error, so the daemon cannot be used to probe other users' files.
- Limits: 128 control connections at once with a 5 second request timeout, and 256
  tunnels per non-root user (4096 in total).
- The systemd unit keeps only `CAP_DAC_READ_SEARCH` (to read keys owned by other users)
  and `CAP_CHOWN` (to hand each tunnel socket to its owner), with a read-only home, a
  private `/tmp`, and a system-call filter.
- Logs contain fingerprints, paths, and the method and path of each request at `debug`.
  They never contain key material, headers, or bodies.

## Accepted risks

- **Root-equivalent Docker access.** Anyone who can use a tunnel controls the remote
  Docker daemon, which is root-equivalent there. Use a dedicated SSH user and restrict
  its key with `from="<dockssh host>",no-pty,no-agent-forwarding,no-X11-forwarding`.
- **Shared control plane.** Any local user can list and inspect all tunnels, and can
  create a tunnel with their own key to any host the daemon can reach.
- **First connection under `accept-new`.** A man-in-the-middle on the very first
  connection to a new host would be recorded. Pin the key yourself or use `strict` when
  that matters.
- **Unencrypted state.** The database holds host names, user names, and key paths, never
  key material. `/var/lib/dockssh` is mode `0700`, owned by root.

## Releases

Release tarballs come with `SHA256SUMS` and an SSH signature `SHA256SUMS.sig`. Verify
them with `verify-release.sh`, as described in [QUICKSTART.md](QUICKSTART.md).

# Security model

This page explains what dockssh protects, what it trusts, and what you must still
decide. The full review is in [SECURITY.md](https://github.com/walker95/dockssh/blob/main/SECURITY.md).

## What runs where

- The **daemon** runs as **root** under systemd. Its sandbox limits it to the capabilities it needs
  (`CAP_DAC_READ_SEARCH` to read keys owned by others, and `CAP_CHOWN` to set socket owners),
  makes the home directories read-only, and filters system calls.
- The **CLI** runs as any user. It talks to the daemon over a local Unix socket.
- The daemon listens on **local Unix sockets only**. Nothing listens on a network port.

## Who can do what

| Action | Who |
| --- | --- |
| Use the control socket at all | Any local user |
| Create a tunnel | Any allowed user, with a key they own (or any key, as root) |
| Read tunnels: `list`, `inspect`, `metrics` | Any local user |
| Change tunnels: `wake`, `sleep`, `destroy`, `prune` | The tunnel's owner, or root |
| Repair the database: `db repair --apply` | Root only |

## Keys

- A key must be **owned by the tunnel's owner**, or the owner must be root. The check is
  done at create time and again at every connect. So a user cannot use another user's
  key, and no local user can use root's key.
- The key file must not be a symlink, and it must not be readable by group or others
  (`chmod 600`). dockssh opens the file without following symlinks, and checks the owner
  and mode on the open file. This closes a race in which a path could be swapped
  after the check.
- Keys are read where they are. They are not copied into dockssh's state.
- Keep keys outside `/tmp` and `/var/tmp`. The service has its own private `/tmp`.

## Host keys

- Default policy is **accept-new**: the first key seen for a host is recorded, so no prompt is needed.
  Keys a user's tunnels learn this way go to `/var/lib/dockssh/known_hosts.d/<uid>`, so one
  user's first-use key is never trusted for another user's tunnels. Root's go to the shared file. The first connection is not verified, so a man-in-the-middle at that moment would be recorded. Verify the fingerprint yourself, or use `--host-key-policy strict`, when that risk matters to you.
- `strict` refuses any unknown host key.
- A key found in the **tunnel owner's `~/.ssh/known_hosts`** is trusted too. That is the same
  trust `ssh` uses for that user, so a host you can already reach with `ssh` needs no extra pinning.
  Set `DOCKSSH_OWNER_KNOWN_HOSTS=off` to ignore owner trust stores.
- A key that changes is always refused, with the fingerprint in the message.

## Socket permissions

- `ctl.sock` is mode `0666`. Each tunnel socket is mode `0600`, owned by the tunnel's owner.
- Dockssh never removes or follows a symlink or a foreign file at a socket path.

## Accepted risks

These are known limits, and you should decide whether they are acceptable for you.

- **Root-equivalent Docker access.** Anyone who can use a tunnel can control the remote
  Docker daemon, which is root-equivalent there. Limit the SSH key's access on the remote
  host with `authorized_keys` options, for example `from="<dockssh host>",no-pty,no-agent-forwarding,no-X11-forwarding`.
- **Root daemon.** A bug in dockssh, or in a library it uses, could run with root
  privileges. The sandbox limits the damage, but does not remove it.
- **Any local user can use the daemon's network path.** Any local user can list and inspect
  every tunnel, and can create a tunnel with their own key to any host the daemon can reach.
  Only the owner or root can change a tunnel. This follows from opening `ctl.sock` to all users.
- **Target names in refusal messages.** A 503 message names the SSH target. Any local user can see it.
- **Unencrypted state.** The database holds host names, user names, and key paths. It never
  holds key material.

## Reporting a vulnerability

Use GitHub's private vulnerability reporting on the repository (Security tab). Do not open a
public issue for a security problem.

# Troubleshooting

Each entry shows the message you see, what it means, and what to do.

## `cannot reach dockssh daemon at /run/dockssh/ctl.sock` (exit 3)

The daemon is not running.

- Check: `systemctl status dockssh`.
- Start it: `sudo systemctl start dockssh`.

## `ssh key: ... is readable by group or others; use chmod 600` (exit 2)

Fix the file mode: `chmod 600 /path/to/key`. The key check runs at create and at every connect.

## `ssh key: ... does not exist, or is not a regular file owned by you` (exit 2)

The path is wrong, or the key belongs to someone else. Use your own key, or run the command
as root. The message is the same in every case on purpose, so that one user cannot use the
daemon to learn about another user's files.

## `host key: unknown host key SHA256:... for HOST:PORT`

The host key is not in the dockssh known hosts file, or in the owner's `~/.ssh/known_hosts`.
If you can already `ssh` to the host as the owner, the key is trusted, so check that first.
Otherwise check the fingerprint with the host's owner, then add the key:

```sh
ssh-keyscan HOST >> /var/lib/dockssh/known_hosts   # after you verify the fingerprint
```

With the default `accept-new`, a new key is recorded automatically. Use `--host-key-policy strict` if you want unknown keys refused.

## `host key: host key for HOST:PORT changed`

The remote host now presents a different key. This can mean a reinstall, or a
man-in-the-middle attack. Do not just accept it. Check with the host's owner first. Only
after that, remove the old line from the file the message names: `/var/lib/dockssh/known_hosts`,
`/var/lib/dockssh/known_hosts.d/<uid>`, or your own `~/.ssh/known_hosts`.

## `no ssh session: ...`, or `timed out: tcp connect and ssh handshake`

The host cannot be reached, or the SSH login failed. Check the host name, the port, the
firewall, and the key (`ssh -i KEY -p PORT USER@HOST` from the same machine). The message
after the colon says which step failed.

## `tunnel is failed; it retries automatically after the cooldown, or run dockssh wake` (503)

Dockssh tried every host for the allowed number of rounds, and gave up. It retries on its
own after the cooldown. Run `dockssh wake NAME` to retry now. `dockssh inspect NAME` shows the last error.

## `tunnel is at max_streams; retry later` (503)

The tunnel has as many streams open as `--max-streams` allows. Retry, or create a tunnel
with a higher limit.

## `could not open a channel to the remote docker socket`

The remote socket path is wrong, or the SSH user cannot use it. Check `--remote-sock`, and
make sure the SSH user is in the `docker` group on the remote host.

## `This node is not a swarm manager. Worker nodes can't be used to view or modify cluster state.`

This is Docker's own message, not dockssh's. The host is a Swarm worker, and swarm
commands need a manager. Create the tunnel to a manager node, or run the command against
a standalone host. Other commands work on workers.

## Keys in `/tmp` or `/var/tmp` cannot be found

The service has a private `/tmp`. Move the key somewhere under `/home`, `/root`, or `/etc`.

## Docker context exists but `docker --context NAME ps` fails

Check `dockssh list`. If the tunnel is `failed`, run `dockssh wake NAME`. If it is `idle`,
the first request opens the session, so a slow first request is normal.

## Where to look

```sh
journalctl -u dockssh --since "10 min ago"
dockssh inspect NAME
```

Raise `DOCKSSH_LOG` to `debug` for detail, as described in [Configuration](Configuration).

# Commands

Run `dockssh <command> --help` for full help with examples.

| Command | What it does |
| --- | --- |
| `dockssh create NAME --host HOST [--host HOST ...] [--key PATH]` | Creates a tunnel. Checks each host over SSH first. Add `--context` to create a Docker context named NAME. |
| `dockssh create ... --print-uri` | Prints only the `unix://` URI, for `DOCKER_HOST=$(...)` in scripts. |
| `dockssh create ... --no-verify` | Skips the SSH and `/info` check. Use it for offline setup. |
| `dockssh list [--json]` | Lists tunnels and their states. |
| `dockssh inspect NAME [--json]` | Shows state, active host, per-host RTT and role, counters, and warnings. |
| `dockssh wake NAME` | Opens the session now. Optional: the first Docker request does this on its own. Also recovers a `failed` tunnel. |
| `dockssh sleep NAME` | Closes the session. The tunnel stays. |
| `dockssh destroy NAME [--force]` | Removes the tunnel, its socket, and its Docker context. Refuses while streams are in flight; `--force` overrides. |
| `dockssh prune [--dry-run]` | Removes tunnels whose socket is gone and that are not in use. You can only prune your own tunnels, unless you are root. |
| `dockssh metrics` | Prints Prometheus text from the daemon. See [Operations](Operations). |
| `dockssh db list` / `db get NAME` | Shows stored records (read-only). |
| `sudo dockssh db repair [--apply]` | Reports damaged stored records. With `--apply`, backs them up and deletes the unreadable ones. Root only. |
| `dockssh completions bash\|zsh\|fish` | Prints shell completion. |
| `dockssh --server` | Runs the daemon. The systemd unit does this. |

## Flags on `create`

| Flag | Default | Meaning |
| --- | --- | --- |
| `--host HOST[:PORT]` | required | SSH target. Repeat for several hosts. |
| `--user USER` | `root` | SSH user on every target. |
| `--key PATH` | `~/.ssh/id_ed25519` of the user running dockssh | Absolute path to the private key. See [Security model](Security-Model) for who may use it. |
| `--port PORT` | `22` | Port for hosts given without one. |
| `--remote-sock PATH` | `/var/run/docker.sock` | Docker socket on the remote host. |
| `--idle-ttl SECS` | `600` | Idle time before the session closes (10 to 86400). |
| `--max-streams N` | `64` | Concurrent streams allowed (1 to 1024). Extra requests get 503. |
| `--host-key-policy accept-new\|strict` | `accept-new` | `accept-new` trusts a new host's key on first use and records it. A key that later changes is always refused. `strict` refuses unknown keys. |
| `--context` | off | Also creates a Docker context with the tunnel's name. |
| `--print-uri` | off | Prints only the socket URI. |
| `--no-verify` | off | Skips the SSH check at create time. |

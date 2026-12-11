# Concepts

## Tunnel

A tunnel is a named link from a local Unix socket to one remote Docker socket. You create
it with `dockssh create`. A tunnel has:

- a **name** (lowercase letters, digits, and `-`, up to 63 characters),
- a **local socket**, `/run/dockssh/tunnels/<name>.sock`,
- one or more **target hosts** (SSH targets), and
- the **remote socket** to forward to (default `/var/run/docker.sock`).

## Session and streams: one connection, many requests

A tunnel keeps **one SSH connection** (a session) open to one of its hosts.

Each Docker request becomes a **stream**: a separate channel inside that session. So
several `docker` commands can run at the same time over one SSH connection, with no new
handshake for each. A stream is a lane on the same road.

If the session drops, its streams fail. The next request opens a new session.

## Hosts and the active host

A tunnel can list several hosts. Dockssh uses the fastest healthy host as the **active host**. The active host is
probed over its open connection, and standby hosts are not probed. A tunnel keeps one
connection, and it moves to another host only after the active host fails. A single
failed probe does not count. The host is marked unhealthy after three failed probes in a row.

If the active host fails, dockssh fails over to the next healthy host. A failed host stays
out of rotation for a cooldown (60 seconds by default).

## Swarm role

For each host, dockssh reads its Docker role from `/info`: `standalone`, `manager`, or
`worker`. The role is shown by `dockssh inspect`. It is **not** used to refuse anything.
Swarm commands on a worker are refused by Docker itself, with its own message.

## Tunnel states

| State | Meaning |
| --- | --- |
| `idle` | No session is open. The first request opens one. |
| `connecting` | A session is being opened. |
| `active` | A session is open and streams may run. |
| `draining` | Session open, no streams. The idle timer is running. |
| `backoff` | A connect round failed. Dockssh waits, then retries. |
| `failed` | Retries are exhausted. Requests get 503 until the cooldown passes, or until `wake`. |

## Idle timeout

When the last stream ends, the idle timer starts (600 seconds by default). If no new stream
arrives before it expires, the session closes. The tunnel stays, and goes back to `idle`.

## Owner

The user who creates a tunnel is its **owner**. Only the owner or root can change or remove
it (`wake`, `sleep`, `destroy`, `prune`). Any local user can list and
inspect tunnels.

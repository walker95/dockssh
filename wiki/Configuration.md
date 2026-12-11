# Configuration

Dockssh is configured with flags and environment variables. There is no config file. A
systemd environment file, `/etc/dockssh/dockssh.env`, is optional and only sets variables.

Flags and variables apply to the daemon (`--server`) unless noted. Every flag also reads
its environment variable, and a flag given on the command line wins.

| Flag | Variable | Default | Meaning |
| --- | --- | --- | --- |
| `--log-level LEVEL` | `DOCKSSH_LOG` | `info` | `error`, `warn`, `notice`, `info`, `debug`, `trace`. See below. |
| `--run-dir DIR` | `DOCKSSH_RUN_DIR` | `/run/dockssh` | Sockets directory. Also used by the CLI to find the daemon. |
| `--state-dir DIR` | `DOCKSSH_STATE_DIR` | `/var/lib/dockssh` | Database and known hosts. |
| `--group NAME` | `DOCKSSH_GROUP` | `dockssh` | Group allowed to use the control socket. Root is always allowed. |
| `--known-hosts PATH` | `DOCKSSH_KNOWN_HOSTS` | `<state-dir>/known_hosts` | Host key file. |
| (none) | `DOCKSSH_OWNER_KNOWN_HOSTS` | on | Set to `off` to ignore the tunnel owner's `~/.ssh/known_hosts`. |
| `--connect-timeout SECS` | `DOCKSSH_CONNECT_TIMEOUT` | `10` | TCP connect plus SSH handshake. |
| `--channel-timeout SECS` | `DOCKSSH_CHANNEL_TIMEOUT` | `10` | Opening one channel to the remote socket. |
| `--probe-interval SECS` | `DOCKSSH_PROBE_INTERVAL` | `60` | How often hosts are measured. |
| `--unhealthy-cooldown SECS` | `DOCKSSH_UNHEALTHY_COOLDOWN` | `60` | How long a failed host stays out of rotation. |
| `--max-rounds N` | `DOCKSSH_MAX_ROUNDS` | `10` | Failed connect rounds before a tunnel is `failed`. |
| `--backoff-base-ms MS` | `DOCKSSH_BACKOFF_BASE_MS` | `500` | Backoff base. It doubles each round. |
| `--backoff-max SECS` | `DOCKSSH_BACKOFF_MAX` | `30` | Backoff cap. |
| `--wait-limit SECS` | `DOCKSSH_WAIT_LIMIT` | `30` | How long a new request waits for a session before getting 503. |

`DOCKSSH_DOCKER_BIN` (the CLI's `docker` binary) is only used by tests.

## Log levels

Each level includes the ones before it.

| Level | Shows |
| --- | --- |
| `error` | Only errors. |
| `warn` | Warnings and errors. |
| `notice` | Lifecycle events and refusals: daemon start and stop, a tunnel created, destroyed, or failed, a host key refused, an owner refusal. |
| `info` (default) | Everything at info: connections, session establishment, probe results. |
| `debug` | State transitions, SSH connect timings, and each request's method and path. Headers and bodies are never logged. |
| `trace` | Everything above, plus per-channel detail. |

Logs go to stderr, which systemd sends to the journal. Read them with `journalctl -u dockssh`.

## Example environment file

```sh
# /etc/dockssh/dockssh.env
DOCKSSH_LOG=notice
DOCKSSH_PROBE_INTERVAL=120
```

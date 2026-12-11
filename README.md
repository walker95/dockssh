# dockssh

Multiplex Docker API access to remote hosts over one SSH session.

`dockssh` gives local Docker clients a Unix socket per tunnel. Every Docker
request (API calls, `exec`, `logs -f`, `build`) is carried over one shared SSH
session to the remote `docker.sock`. A tunnel can list several hosts, such as
all Swarm managers; the daemon keeps one active session to the lowest-latency
healthy host.

One binary: `dockssh` is the CLI, and `dockssh --server` runs the daemon.

## Status

Planning and early implementation. See [PROJECT.md](PROJECT.md) for the roadmap.
Phases 0 through 4 are implemented and tested on a Linux node. Phase 5 (packaging,
hardening, release) is in progress.

## Requirements

- Linux with systemd (for the daemon). Tested on Ubuntu 22.04.
- On each Docker host, `sshd` allows stream-local forwarding. This is the OpenSSH default (`AllowStreamLocalForwarding yes`).
- The SSH user can read `/var/run/docker.sock`, usually by being in the `docker` group.
- Any Docker host works as a target: a standalone host running Compose services, a Swarm manager, or a Swarm worker. `create` checks each target over SSH, and `inspect` shows each host's role. dockssh never refuses a command by type. Swarm commands on a worker fail with Docker's own "not a swarm manager" error, and all other commands run.

## Install

See [QUICKSTART.md](QUICKSTART.md) for download, verification, install, and first use.

## Usage (summary)

```sh
# One tunnel to a single host, exposed as a Docker context named "ci"
sudo dockssh create ci --host 10.0.0.5 --key /etc/dockssh/id_ed25519 --context
docker --context ci ps

# A Swarm: one tunnel over all managers. The session goes to the fastest healthy one.
sudo dockssh create swarm --host 10.0.1.1 --host 10.0.1.2 --host 10.0.1.3 \
  --key /etc/dockssh/id_ed25519 --context
dockssh inspect swarm

# CI: use the socket URI directly, without a Docker context
export DOCKER_HOST=$(dockssh create job-42 --host 10.0.0.5 --key /etc/dockssh/id_ed25519 --print-uri)
docker build .
dockssh destroy job-42   # refuses only while streams are in flight; --force overrides
```

Keys: without `--key`, dockssh uses `~/.ssh/id_ed25519` of the user running it. The daemon reads the key file you give with `--key`. Keep keys outside `/tmp` and `/var/tmp`, because the service has a private `/tmp` (`PrivateTmp=yes`). The file must be owned by
you, or you must be root, and it must not be readable by group or others. Any user's
key works this way. Nothing needs copying.

Logging: `--log-level` (or `DOCKSSH_LOG`) takes `error`, `warn`, `notice`, `info`
(default), `debug`, or `trace`. `notice` shows lifecycle changes and refusals only.
`debug` adds state transitions, SSH connect timings, and each request's method and
path. `trace` adds more detail on the stream path.

Create the key with `ssh-keygen -t ed25519`, then add its public key to the
remote user's `authorized_keys` and record the host key (or use
`--host-key-policy accept-new` on first use).

## Security model

A forwarded Docker socket is root-equivalent on the remote host. Use a dedicated
SSH user in the `docker` group, with `authorized_keys` options
`no-pty,no-agent-forwarding,no-X11-forwarding`. See [SECURITY.md](SECURITY.md).

## Quick start (development)

```sh
cargo build -p dockssh
./target/debug/dockssh --server --run-dir /tmp/dockssh/run --state-dir /tmp/dockssh/state &
./target/debug/dockssh --run-dir /tmp/dockssh/run create ci --host 10.0.0.5 --key /etc/dockssh/id_ed25519
./target/debug/dockssh --run-dir /tmp/dockssh/run list
```

Shell completion: `dockssh completions bash|zsh|fish`.

Release tarball: `scripts/build-release.sh` (run on the Linux build node; needs the
`x86_64-unknown-linux-musl` target and `musl-gcc`).

## License

MIT. See [LICENSE](LICENSE).

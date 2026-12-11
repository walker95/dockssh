# dockssh quickstart

dockssh gives Docker clients a local Unix socket for a remote Docker host. Every
request goes over one SSH session to that host's Docker socket. This guide takes you
from a release download to a working Docker context.

## Requirements

- Linux with systemd, x86_64. The release binary is static and runs on any distribution.
- The remote host runs `sshd` with stream-local forwarding allowed. OpenSSH defaults to `AllowStreamLocalForwarding yes`.
- The SSH user on the remote host can use `/var/run/docker.sock`, usually by being in the `docker` group.

## 1. Download and verify

Download these three files from the release page:

- `dockssh-<version>-linux-x86_64.tar.gz`
- `SHA256SUMS`
- `SHA256SUMS.sig`

Verify them with `verify-release.sh` and the project's `allowed_signers` file. Get both from the
repository's `packaging/` directory, not from the release page, because the release page is
where a tampered file would be swapped in:

```sh
sh verify-release.sh allowed_signers dockssh-<version>-linux-x86_64.tar.gz
```

The script checks the checksum, then the signature. It stops on the first mismatch. Get

## 2. Install

```sh
tar xzf dockssh-<version>-linux-x86_64.tar.gz
cd dockssh-<version>-linux-x86_64
sudo ./install.sh
```

This installs the binary, the systemd unit, and shell completions.
It does not start the service. Uninstall with `sudo ./install.sh --uninstall`, and add
`--purge` to remove state and configuration too.

## 3. Pin the remote host key

By default, dockssh (`accept-new`) trusts a new host's key on first use and records it. A key that
later changes is refused. To check the fingerprint before the first connection, pin it yourself:

```sh
ssh-keyscan HOST > /tmp/host.key && ssh-keygen -lf /tmp/host.key
sudo sh -c 'cat /tmp/host.key >> /var/lib/dockssh/known_hosts'
```

To refuse unknown keys instead, pass `--host-key-policy strict` to `create`.

## 4. Start the service

```sh
sudo systemctl enable --now dockssh
dockssh list
```

## 5. Create a tunnel and use it

The `--key` file must be readable by the daemon. Its owner must be you, or you must run
the command as root.

```sh
sudo dockssh create ci --host HOST --key /home/you/.ssh/id_ed25519 --context
docker --context ci ps
```

`--context` creates a Docker context named `ci`. Without it, print the socket URI with
`--print-uri` and set `DOCKER_HOST` yourself.

Other commands:

```sh
dockssh inspect ci          # state, host, RTT, Swarm role, counters
dockssh metrics             # Prometheus text, over the control socket
dockssh destroy ci          # removes the tunnel and its context
```

A tunnel connects the first time a Docker request needs it. `wake` is only for recovery.

## Keys and paths

Keep keys outside `/tmp` and `/var/tmp`. The service has a private `/tmp`, so it cannot
see files there.

## Troubleshooting

- `cannot reach dockssh daemon`: the service is not running. Check `systemctl status dockssh`.
- `host key ... unknown`: repeat step 3 for that host.
- More detail: `sudo systemctl edit dockssh` and set `DOCKSSH_LOG=debug` in the environment file `/etc/dockssh/dockssh.env`, then restart.

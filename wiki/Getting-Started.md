# Getting started

This page is a short tour. The full steps, with verification, are in
[QUICKSTART.md](https://github.com/walker95/dockssh/blob/main/QUICKSTART.md).

## What you need

- A Linux machine with systemd (x86_64). This is where dockssh runs.
- The remote Docker host, reachable over SSH, with `sshd` allowing stream-local forwarding.
  OpenSSH allows it by default.
- An SSH key that can log in to the remote host's SSH user, and that user can use
  `/var/run/docker.sock` (usually via the `docker` group).

## Five steps

1. **Download and verify** the release: the tarball, `SHA256SUMS`, and `SHA256SUMS.sig`.
   Check them with `verify-release.sh` and the project's `allowed_signers` file.
2. **Install:** `tar xzf dockssh-<version>-linux-x86_64.tar.gz`, then `sudo ./install.sh`.
3. **Pin the remote host key:** check its fingerprint, then add it to
   `/var/lib/dockssh/known_hosts`.
4. **Start the service:** `sudo systemctl enable --now dockssh`.
5. **Create a tunnel and use it:**
   ```sh
   sudo dockssh create ci --host HOST --key /path/to/key --context
   docker --context ci ps
   ```

## Where things live

| What | Where |
| --- | --- |
| Binary | `/usr/bin/dockssh` |
| Service unit | `/etc/systemd/system/dockssh.service` |
| Optional environment file | `/etc/dockssh/dockssh.env` |
| Tunnel sockets | `/run/dockssh/tunnels/<name>.sock` |
| Control socket | `/run/dockssh/ctl.sock` |
| State database and known hosts | `/var/lib/dockssh/` |

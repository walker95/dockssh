# dockssh

dockssh gives your local Docker client a Unix socket for a **remote** Docker host. Docker
requests travel over **one SSH session** to that host's `/var/run/docker.sock`. You keep
using `docker` as usual, with `--context` or `DOCKER_HOST`.

**Who it is for:** teams that run Docker on several hosts (standalone hosts running
Compose, Swarm managers, CI runners) and want one secure, low-overhead path to each.

## Start here

- [Getting started](Getting-Started): install, first tunnel, first `docker` command
- [Concepts](Concepts): tunnels, sessions, streams, hosts, and states
- [Commands](Commands): every command and flag
- [Configuration](Configuration): flags, environment variables, and log levels
- [Operations](Operations): service management, logs, metrics, upgrades, uninstall
- [Security model](Security-Model): who can do what, and the accepted risks
- [Troubleshooting](Troubleshooting): error messages and what to do about them
- [FAQ](FAQ)

## Project links

- Source and releases: https://github.com/walker95/dockssh
- Quick start in the repository: [QUICKSTART.md](https://github.com/walker95/dockssh/blob/main/QUICKSTART.md)
- Roadmap and design notes: [PROJECT.md](https://github.com/walker95/dockssh/blob/main/PROJECT.md)
- License: MIT

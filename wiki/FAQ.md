# FAQ

**Do I need root to use dockssh?**
No. The daemon runs as root, and you need to be in the `dockssh` group (or be root) to use
the control socket. You create tunnels with your own key.

**Can I use it with a single Docker host, not a Swarm?**
Yes. Any Docker host works: standalone, Swarm manager, or Swarm worker. Only the host's
role is reported, and Docker enforces its own rules.

**Do I need `dockssh wake`?**
No. The first Docker request opens the session. `wake` is for recovery, and for
opening the session ahead of time.

**Does it work with several hosts?**
Yes. One tunnel can list several hosts. The session goes to the fastest healthy host, and
moves to another host if the active one fails.

**Is my key copied anywhere?**
No. Dockssh reads the key file where it is, each time it connects. It does not store the
key in its database.

**Where is the state kept?**
In `/var/lib/dockssh`: the tunnel records and the known hosts file. It is root-only, and it
can be recreated.

**Does it run on macOS or Windows?**
No. The daemon runs on Linux with systemd, and the release is built for Linux x86_64 only.

**Does it open a network port?**
No. The daemon listens on local Unix sockets only.

**Can many `docker` commands run at once?**
Yes. They share one SSH connection to the host, each in its own channel. See
[Concepts](Concepts).

**Is it production ready?**
Not yet. It is tested on a Linux build node and on a live host, but it has not been
load-tested at large scale, and has not been installed on other distributions. See the
roadmap in [PROJECT.md](https://github.com/walker95/dockssh/blob/main/PROJECT.md) for what
is still open.

**How do I report a bug or a vulnerability?**
Bugs: open an issue on the repository. Vulnerabilities: use the private vulnerability
reporting on the Security tab.

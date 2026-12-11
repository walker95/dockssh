# Operations

## Service

```sh
sudo systemctl status dockssh
sudo systemctl restart dockssh      # tunnels are restored from the database
sudo systemctl stop dockssh         # drains in-flight streams for up to 30 s, then closes sessions
```

On restart, every stored tunnel comes back `idle`. Its socket is recreated, and its Docker
context keeps working. No re-creation is needed.

## Logs

```sh
journalctl -u dockssh -f                       # follow live
journalctl -u dockssh --since "1 hour ago"
DOCKSSH_LOG=debug   # set in /etc/dockssh/dockssh.env, then restart
```

Use `notice` in production for lifecycle events and refusals. Use `debug` only while
investigating, because it logs every request's method and path.

## Metrics

Metrics are read over the control socket, so no HTTP port is opened:

```sh
dockssh metrics
```

It prints Prometheus text. It includes counters for streams served and refused, probes
ok and failed, owner refusals, and SSH connections by reason (wake, reconnect, failover,
verify). It also has per-tunnel gauges and counters: active streams, reconnects, failovers,
and switches. Any local user can read them.

To collect them with Prometheus, write the output to a file on a schedule, and let
node_exporter's textfile collector read it:

```sh
dockssh metrics > /var/lib/node_exporter/textfile/dockssh.prom.tmp \
  && mv /var/lib/node_exporter/textfile/dockssh.prom.tmp /var/lib/node_exporter/textfile/dockssh.prom
```

Run that from cron or a systemd timer.

## Upgrades

1. Download the new release and verify it (see [Getting started](Getting-Started)).
2. Extract it and run `sudo ./install.sh`. It replaces the binary and the unit, and keeps the
   environment file and state.
3. Run `sudo systemctl restart dockssh`.

If you upgrade over a version with a different state format, the daemon refuses to start,
and the log says so. Keep a copy of `/var/lib/dockssh` before upgrading.

## Backups

You do not need to back up `/var/lib/dockssh`. Tunnel records can be recreated with
`dockssh create`, and the known hosts file can be recreated with `ssh-keyscan`. Protect the
directory with its permissions (it is root-only), and remove a tunnel with `destroy`
rather than by deleting files.

## Uninstall

```sh
sudo systemctl disable --now dockssh
sudo ./install.sh --uninstall           # keeps /var/lib/dockssh
sudo ./install.sh --uninstall --purge   # also removes state and configuration
```

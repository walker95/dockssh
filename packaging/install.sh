#!/bin/sh
# Installs or removes dockssh from an unpacked release tarball. Run as root.
#
#   ./install.sh               install (safe to run again)
#   ./install.sh --uninstall   stop the service and remove the binary, unit and completions;
#                              keeps /var/lib/dockssh (records, known_hosts)
#   ./install.sh --uninstall --purge
#                              also removes /var/lib/dockssh and /etc/dockssh
set -eu

PREFIX=${PREFIX:-/usr}
HERE=$(cd "$(dirname "$0")" && pwd)
ACTION=install
PURGE=0

for arg in "$@"; do
  case "$arg" in
    --uninstall) ACTION=uninstall ;;
    --purge) PURGE=1 ;;
    -h|--help)
      sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'
      exit 0 ;;
    *) echo "install.sh: unknown option: $arg" >&2; exit 2 ;;
  esac
done

if [ "$(id -u)" -ne 0 ]; then
  echo "install.sh: run as root" >&2
  exit 1
fi
if [ "$PURGE" -eq 1 ] && [ "$ACTION" != uninstall ]; then
  echo "install.sh: --purge only applies with --uninstall" >&2
  exit 2
fi

BIN="$PREFIX/bin/dockssh"
UNIT=/etc/systemd/system/dockssh.service
BASH_COMP=/usr/share/bash-completion/completions/dockssh
ZSH_COMP=/usr/share/zsh/site-functions/_dockssh
FISH_COMP=/usr/share/fish/vendor_completions.d/dockssh.fish

if [ "$ACTION" = install ]; then
  # The daemon runs as root. ctl.sock is open to every local user; owner checks apply.
  install -d -m 0755 -o root -g root /etc/dockssh
  install -d -m 0700 -o root -g root /var/lib/dockssh

  install -m 0755 "$HERE/bin/dockssh" "$BIN"
  install -m 0644 "$HERE/dockssh.service" "$UNIT"

  if [ ! -e /etc/dockssh/dockssh.env ]; then
    install -m 0640 -o root -g dockssh "$HERE/dockssh.env.example" /etc/dockssh/dockssh.env
  fi

  install -d /usr/share/bash-completion/completions /usr/share/zsh/site-functions \
    /usr/share/fish/vendor_completions.d
  install -m 0644 "$HERE/completions/dockssh.bash" "$BASH_COMP"
  install -m 0644 "$HERE/completions/_dockssh" "$ZSH_COMP"
  install -m 0644 "$HERE/completions/dockssh.fish" "$FISH_COMP"

  if command -v systemctl >/dev/null 2>&1; then
    systemctl daemon-reload
    # On an upgrade, restart the running service so it uses the new binary.
    # The daemon drains in-flight streams on SIGTERM first.
    if systemctl is-active --quiet dockssh; then
      systemctl restart dockssh
      echo "dockssh restarted with the new binary"
    fi
  fi
  echo "dockssh installed at $BIN"
  echo "Next: systemctl enable --now dockssh"
  exit 0
fi

# uninstall
if command -v systemctl >/dev/null 2>&1; then
  systemctl disable --now dockssh 2>/dev/null || true
fi
rm -f "$BIN" "$UNIT" "$BASH_COMP" "$ZSH_COMP" "$FISH_COMP"
if command -v systemctl >/dev/null 2>&1; then
  systemctl daemon-reload
fi

if [ "$PURGE" -eq 1 ]; then
  rm -rf /var/lib/dockssh /etc/dockssh
  echo "dockssh removed, including state and configuration"
else
  echo "dockssh removed. State kept in /var/lib/dockssh (use --purge to remove it)"
fi

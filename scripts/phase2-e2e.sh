#!/usr/bin/env bash
# Phase 2 end-to-end checks that need real users, signals and a real crash.
# Runs ON the Linux build node as root. Creates two test users and the
# `dockssh` group, and removes them again on exit.
#
# Usage: phase2-e2e.sh <path-to-dockssh-binary>
set -uo pipefail

BIN_SRC=${1:?path to dockssh binary}
WORK=/var/tmp/dockssh-e2e
BIN=$WORK/bin/dockssh
RUN=$WORK/run
STATE=$WORK/state
OUTSIDER=dsx-outsider
MEMBER=dsx-member
PASS=0
FAIL=0

check() { # check <name> <0|1>
  if [ "$2" -eq 0 ]; then echo "PASS  $1"; PASS=$((PASS+1));
  else echo "FAIL  $1"; FAIL=$((FAIL+1)); fi
}

cleanup() {
  [ -n "${DPID:-}" ] && kill -9 "$DPID" 2>/dev/null
  pkill -9 -f "$BIN --server --run-dir $RUN" 2>/dev/null
  sleep 0.3
  rm -rf "$WORK"
  userdel "$OUTSIDER" 2>/dev/null
  userdel "$MEMBER" 2>/dev/null
  # Remove the group only if this run created it.
  if [ "${CREATED_GROUP:-0}" = 1 ]; then groupdel dockssh 2>/dev/null; fi
}
trap cleanup EXIT

rm -rf "$WORK"; mkdir -p "$WORK/bin" "$RUN" "$STATE"
cp "$BIN_SRC" "$BIN"; chmod 755 "$WORK" "$WORK/bin" "$BIN"

if ! getent group dockssh >/dev/null; then
  groupadd dockssh; CREATED_GROUP=1
fi
id "$OUTSIDER" >/dev/null 2>&1 || useradd --no-create-home --shell /usr/sbin/nologin "$OUTSIDER"
id "$MEMBER" >/dev/null 2>&1 || useradd --no-create-home --shell /usr/sbin/nologin -G dockssh "$MEMBER"

start_daemon() {
  "$BIN" --server --run-dir "$RUN" --state-dir "$STATE" >>"$WORK/daemon.log" 2>&1 &
  DPID=$!
  for _ in $(seq 100); do
    [ -S "$RUN/ctl.sock" ] && "$BIN" --run-dir "$RUN" list >/dev/null 2>&1 && return 0
    sleep 0.05
  done
  echo "daemon did not start"; cat "$WORK/daemon.log"; exit 1
}

as_user() { # as_user <user> <args...>
  local u=$1; shift
  setpriv --reuid="$u" --regid="$u" --clear-groups "$BIN" --run-dir "$RUN" "$@"
}

start_daemon
KEY=/etc/ssh/ssh_host_ed25519_key   # any absolute, existing file works for Phase 2
"$BIN" --run-dir "$RUN" create seed --host 10.0.0.5 --key "$KEY" --no-verify >/dev/null
check "root may create a tunnel" $?

echo "== permissions"
# Layer 1: file mode on ctl.sock (0660, group dockssh). Outsider cannot open it.
as_user "$OUTSIDER" list >/dev/null 2>&1
rc=$?
[ "$rc" -eq 3 ]; check "outsider blocked by socket mode (exit 3, cannot reach)" $?

# Layer 2: SO_PEERCRED check. Open the socket to everyone to test the daemon's own check.
chmod 0666 "$RUN/ctl.sock"
out=$(as_user "$OUTSIDER" list 2>&1); rc=$?
[ "$rc" -eq 4 ] && echo "$out" | grep -q 'not allowed'; check "outsider denied by daemon peer check (exit 4)" $?
chmod 0660 "$RUN/ctl.sock"

setpriv --reuid="$MEMBER" --regid="$MEMBER" --groups dockssh "$BIN" --run-dir "$RUN" list >/dev/null 2>&1
check "group member allowed" $?

echo "== crash during writes"
# Sequential creates run in the background. The daemon is SIGKILLed while
# writes are in flight, then restarted and checked.
(
  for i in $(seq 1 300); do
    "$BIN" --run-dir "$RUN" create "crash$i" --host 10.0.0.5 --key "$KEY" --no-verify >/dev/null 2>&1
  done
) &
LOOP=$!
sleep 1.5
kill -9 "$DPID" 2>/dev/null
wait "$DPID" 2>/dev/null
wait "$LOOP" 2>/dev/null
DPID=""
rm -f "$RUN/ctl.sock"
start_daemon
created=$("$BIN" --run-dir "$RUN" list --json | python3 -c 'import json,sys; print(len(json.load(sys.stdin)))')
echo "INFO  tunnels visible after SIGKILL + restart: $created"
"$BIN" --run-dir "$RUN" db list > "$WORK/db.json" 2>/dev/null
check "state db opens and parses after SIGKILL" $?
python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$WORK/db.json" 2>/dev/null
check "stored records are valid JSON" $?

echo "== restart recovery"
before=$("$BIN" --run-dir "$RUN" list --json | python3 -c 'import json,sys; print(len(json.load(sys.stdin)))')
kill -9 "$DPID"; wait "$DPID" 2>/dev/null
rm -f "$RUN/ctl.sock"
start_daemon
after=$("$BIN" --run-dir "$RUN" list --json | python3 -c 'import json,sys; print(len(json.load(sys.stdin)))')
[ "$before" = "$after" ] && [ "$after" -ge 2 ]; check "tunnel count survives SIGKILL restart ($after)" $?

echo "== completions load in bash"
bash -c "source <(\"$BIN\" completions bash) && complete -p dockssh >/dev/null"
check "bash completion sources and registers dockssh" $?

echo "== shutdown behaviour"
kill -TERM "$DPID"; wait "$DPID" 2>/dev/null; rc=$?
DPID=""
# Phase 2 has no graceful drain yet; SIGTERM ends the process. Recorded, not asserted.
echo "INFO  SIGTERM exit code $rc (graceful drain is phase 4)"

echo
echo "RESULT: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

#!/usr/bin/env bash
# Phase 3 end-to-end checks. Runs ON the Linux build node as root.
#
# Uses the node's own sshd (root@127.0.0.1) as the SSH target. Two Docker
# sockets are used:
#   - a fake socket (scripts/fake_docker.py) for large payloads, streaming,
#     and half-close tests, which must not touch the real daemon;
#   - the real /var/run/docker.sock for read-only checks (version, ps, logs -f).
# Nothing is created, pulled, or run on the real Docker daemon.
#
# Usage: phase3-e2e.sh <dockssh-binary> <ssh-private-key> <fake_docker.py path>
set -uo pipefail

BIN_SRC=${1:?dockssh binary}
KEY=${2:?ssh private key, mode 0600, authorized for root@127.0.0.1}
FAKE_PY=${3:?path to fake_docker.py}
WORK=/var/tmp/dockssh-p3
BIN=$WORK/bin/dockssh
RUN=$WORK/run
STATE=$WORK/state
FAKE_SOCK=$WORK/fake/docker.sock
PASS=0
FAIL=0

check() { # check <name> <0|1>
  if [ "$2" -eq 0 ]; then echo "PASS  $1"; PASS=$((PASS+1));
  else echo "FAIL  $1"; FAIL=$((FAIL+1)); fi
}

cleanup() {
  [ -n "${DPID:-}" ] && kill -9 "$DPID" 2>/dev/null
  [ -n "${FPID:-}" ] && kill -9 "$FPID" 2>/dev/null
  pkill -9 -f "$BIN --server --run-dir $RUN" 2>/dev/null
  pkill -9 -f "fake_docker.py $FAKE_SOCK" 2>/dev/null
  sleep 0.3
  rm -rf "$WORK"
}
trap cleanup EXIT

rm -rf "$WORK"; mkdir -p "$WORK/bin" "$WORK/fake" "$RUN" "$STATE"
cp "$BIN_SRC" "$BIN"; chmod 755 "$WORK" "$WORK/bin" "$BIN"

# Known host key for the loopback target, so the strict policy is exercised for real.
ssh-keyscan -p 22 127.0.0.1 > "$STATE/known_hosts" 2>/dev/null
[ -s "$STATE/known_hosts" ]; check "ssh-keyscan recorded the node's host key" $?

python3 "$FAKE_PY" "$FAKE_SOCK" >"$WORK/fake.log" 2>&1 &
FPID=$!
for _ in $(seq 50); do [ -S "$FAKE_SOCK" ] && break; sleep 0.1; done

"$BIN" --server --run-dir "$RUN" --state-dir "$STATE" >"$WORK/daemon.log" 2>&1 &
DPID=$!
for _ in $(seq 100); do [ -S "$RUN/ctl.sock" ] && break; sleep 0.05; done

T=127.0.0.1
"$BIN" --run-dir "$RUN" create fake --host $T --user root --key "$KEY" --remote-sock "$FAKE_SOCK" --no-verify >/dev/null
check "create tunnel to fake docker" $?
"$BIN" --run-dir "$RUN" wake fake >/dev/null
check "wake opens the SSH session (strict host key, known_hosts pinned)" $?
FSOCK=$RUN/tunnels/fake.sock

echo "== basic relay"
out=$(curl -s --unix-socket "$FSOCK" http://localhost/_ping)
[ "$out" = "OK" ]; check "GET /_ping through tunnel returns OK" $?

echo "== large upload (512 MiB, byte-exact)"
head -c $((512*1024*1024)) /dev/urandom > "$WORK/big.bin"
want=$(sha256sum "$WORK/big.bin" | cut -d' ' -f1)
start=$(date +%s)
got=$(curl -s --unix-socket "$FSOCK" -X POST --data-binary @"$WORK/big.bin" http://localhost/upload | cut -d' ' -f1)
secs=$(( $(date +%s) - start ))
[ "$got" = "$want" ]; check "512 MiB upload arrives intact (sha256 match, ${secs}s)" $?

echo "== streaming (long-lived response, line-by-line)"
curl -sN --unix-socket "$FSOCK" "http://localhost/stream?n=10" | while IFS= read -r line; do
  echo "$(date +%s.%N) $line"
done > "$WORK/stream.txt"
first=$(head -1 "$WORK/stream.txt" | cut -d' ' -f1)
last=$(tail -1 "$WORK/stream.txt" | cut -d' ' -f1)
lines=$(grep -c '^[0-9.]* line ' "$WORK/stream.txt")
python3 -c "import sys; sys.exit(0 if float('$last')-float('$first') > 1.5 and $lines == 10 else 1)"
check "10 chunked lines arrive spread over time, not buffered ($lines lines)" $?

echo "== half-close in both directions"
python3 - "$FSOCK" <<'PY'
import os, socket, sys
path = sys.argv[1]
payload = os.urandom(1 << 20)
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(path)
s.sendall(b"RAW\n" + payload)
s.shutdown(socket.SHUT_WR)          # client half-close: request complete
reply = b""
while True:
    chunk = s.recv(65536)
    if not chunk:                    # server half-close: EOF on our read side
        break
    reply += chunk
expect = f"DONE {len(payload)}\n".encode()  # the server counts the body after the RAW line
sys.exit(0 if reply == expect else 1)
PY
check "request EOF reaches the server and its reply reaches the client" $?

echo "== parallel large transfers share one SSH session"
for i in 1 2 3 4 5; do
  head -c $((50*1024*1024)) /dev/urandom > "$WORK/p$i.bin"
done
# Wait only for the jobs started here. A bare `wait` would also wait for the
# fake Docker server and the daemon, which run in the background too.
pids=()
for i in 1 2 3 4 5; do
  ( sha256sum "$WORK/p$i.bin" | cut -d' ' -f1 > "$WORK/p$i.want" ) &
  pids+=($!)
done
wait "${pids[@]}"
pids=()
for i in 1 2 3 4 5; do
  ( curl -s --unix-socket "$FSOCK" -X POST --data-binary @"$WORK/p$i.bin" http://localhost/upload \
      | cut -d' ' -f1 > "$WORK/p$i.got" ) &
  pids+=($!)
done
wait "${pids[@]}"
ok=0
for i in 1 2 3 4 5; do cmp -s "$WORK/p$i.want" "$WORK/p$i.got" && ok=$((ok+1)); done
[ "$ok" -eq 5 ]; check "5 parallel 50 MiB uploads all intact ($ok/5)" $?
handshakes=$(grep -c "ssh session established" "$WORK/daemon.log")
[ "$handshakes" -eq 1 ]; check "still exactly one SSH handshake ($handshakes)" $?

echo "== real Docker daemon, read-only checks (version, ps, logs -f)"
"$BIN" --run-dir "$RUN" create real --host $T --user root --key "$KEY" >/dev/null
check "create tunnel to real docker (Swarm check passes on this standalone node)" $?
"$BIN" --run-dir "$RUN" wake real >/dev/null
check "wake real tunnel" $?
RSOCK=unix://$RUN/tunnels/real.sock
DOCKER_HOST=$RSOCK docker version --format '{{.Server.Version}}' >/dev/null 2>&1
check "docker version through tunnel" $?
DOCKER_HOST=$RSOCK docker ps --format '{{.Names}}' >/dev/null 2>&1
check "docker ps through tunnel" $?
out=$(DOCKER_HOST=$RSOCK timeout 5 docker logs -f --tail 2 backrest 2>&1)
rc=$?
[ -n "$out" ] && { [ $rc -eq 124 ] || [ $rc -eq 0 ]; }; check "docker logs -f streams output through tunnel" $?

echo "== failure modes"
"$BIN" --run-dir "$RUN" create nosock --host $T --user root --key "$KEY" --remote-sock /nonexistent.sock --no-verify >/dev/null
"$BIN" --run-dir "$RUN" wake nosock >/dev/null
curl -s -m 5 --unix-socket "$RUN/tunnels/nosock.sock" http://localhost/_ping >/dev/null 2>&1
state=$("$BIN" --run-dir "$RUN" inspect nosock --json | python3 -c 'import json,sys; print(json.load(sys.stdin)["state"])')
[ "$state" = "active" ]; check "missing remote socket leaves the session active" $?
out=$(curl -s -m 5 --unix-socket "$FSOCK" http://localhost/_ping); [ "$out" = "OK" ]
check "healthy tunnel still serves after a failed channel" $?

echo "== teardown"
"$BIN" --run-dir "$RUN" sleep fake >/dev/null; check "sleep closes the session" $?
"$BIN" --run-dir "$RUN" destroy real --force >/dev/null 2>&1; "$BIN" --run-dir "$RUN" destroy nosock --force >/dev/null 2>&1
"$BIN" --run-dir "$RUN" destroy fake --force >/dev/null 2>&1
left=$("$BIN" --run-dir "$RUN" list --json | python3 -c 'import json,sys; print(len(json.load(sys.stdin)))')
[ "$left" -eq 0 ]; check "all test tunnels destroyed" $?

echo
echo "RESULT: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

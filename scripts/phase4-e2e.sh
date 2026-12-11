#!/usr/bin/env bash
# Phase 4 end-to-end checks. Runs ON the Linux build node as root.
#
# Three "hosts" are latency proxies (scripts/latency_proxy.py) in front of the
# node's own sshd, at 10, 40 and 80 ms per direction. Killing a proxy drops every
# connection through it, which simulates that host going down. Streams use the
# fake Docker socket (scripts/fake_docker.py). The real Docker daemon is not used.
#
# Usage: phase4-e2e.sh <dockssh-binary> <ssh-key> <fake_docker.py> <latency_proxy.py>
set -uo pipefail

BIN_SRC=${1:?dockssh binary}
KEY=${2:?ssh private key, mode 0600, authorized for root@127.0.0.1}
FAKE_PY=${3:?fake_docker.py}
PROXY_PY=${4:?latency_proxy.py}
WORK=/var/tmp/dockssh-p4
BIN=$WORK/bin/dockssh
RUN=$WORK/run
STATE=$WORK/state
FAKE_SOCK=$WORK/fake/docker.sock
P_A=2201   # 10 ms
P_B=2202   # 40 ms
P_C=2203   # 80 ms
PASS=0
FAIL=0
PROXY_PIDS=()

check() { # check <name> <0|1>
  if [ "$2" -eq 0 ]; then echo "PASS  $1"; PASS=$((PASS+1));
  else echo "FAIL  $1"; FAIL=$((FAIL+1)); fi
}

cleanup() {
  [ -n "${DPID:-}" ] && kill -9 "$DPID" 2>/dev/null
  [ -n "${FPID:-}" ] && kill -9 "$FPID" 2>/dev/null
  for p in "${PROXY_PIDS[@]:-}"; do [ -n "$p" ] && kill -9 "$p" 2>/dev/null; done
  pkill -9 -f "$BIN --server --run-dir $RUN" 2>/dev/null
  pkill -9 -f "latency_proxy.py" 2>/dev/null
  pkill -9 -f "fake_docker.py $FAKE_SOCK" 2>/dev/null
  sleep 0.3
  if [ "$FAIL" -eq 0 ]; then
    rm -rf "$WORK"
  else
    echo "INFO  failures present; logs kept in $WORK"
  fi
}
trap cleanup EXIT

start_proxy() { # start_proxy <listen> <delay_ms>; sets LAST_PROXY
  python3 "$PROXY_PY" "$1" 22 "$2" >>"$WORK/proxy-$1.log" 2>&1 &
  LAST_PROXY=$!
  for _ in $(seq 50); do
    (exec 3<>/dev/tcp/127.0.0.1/"$1") 2>/dev/null && break
    sleep 0.1
  done
}

# Query one field of `inspect --json` for a tunnel. Usage: insp <name> <python-expr on d>
insp() {
  "$BIN" --run-dir "$RUN" inspect "$1" --json \
    | python3 -c "import json,sys; d=json.load(sys.stdin); print($2)"
}

rm -rf "$WORK"; mkdir -p "$WORK/bin" "$WORK/fake" "$RUN" "$STATE"
cp "$BIN_SRC" "$BIN"; chmod 755 "$WORK" "$WORK/bin" "$BIN"

start_proxy $P_A 10;  PROXY_PIDS+=("$LAST_PROXY"); PA=$LAST_PROXY
start_proxy $P_B 40;  PROXY_PIDS+=("$LAST_PROXY"); PB=$LAST_PROXY
start_proxy $P_C 80;  PROXY_PIDS+=("$LAST_PROXY"); PC=$LAST_PROXY

for p in $P_A $P_B $P_C; do
  ssh-keyscan -p "$p" 127.0.0.1 >> "$STATE/known_hosts" 2>/dev/null
done
[ "$(wc -l < "$STATE/known_hosts")" -ge 3 ]; check "host keys recorded for the three proxied hosts" $?

python3 "$FAKE_PY" "$FAKE_SOCK" >"$WORK/fake.log" 2>&1 &
FPID=$!
for _ in $(seq 50); do [ -S "$FAKE_SOCK" ] && break; sleep 0.1; done

export DOCKSSH_PROBE_INTERVAL=2 DOCKSSH_UNHEALTHY_COOLDOWN=3 DOCKSSH_MAX_ROUNDS=3 \
       DOCKSSH_BACKOFF_BASE_MS=200 DOCKSSH_BACKOFF_MAX=2 DOCKSSH_WAIT_LIMIT=10 \
       DOCKSSH_CONNECT_TIMEOUT=3 DOCKSSH_CHANNEL_TIMEOUT=3
"$BIN" --server --run-dir "$RUN" --state-dir "$STATE" >"$WORK/daemon.log" 2>&1 &
DPID=$!
for _ in $(seq 100); do [ -S "$RUN/ctl.sock" ] && break; sleep 0.05; done

T=127.0.0.1
# Config order puts the slowest host first, so selection has to move the session.
"$BIN" --run-dir "$RUN" create multi \
  --host "$T:$P_C" --host "$T:$P_B" --host "$T:$P_A" \
  --key "$KEY" --remote-sock "$FAKE_SOCK" --no-verify >/dev/null
check "create multi-host tunnel (three targets)" $?
"$BIN" --run-dir "$RUN" wake multi >/dev/null
check "wake connects to some host" $?
MSOCK=$RUN/tunnels/multi.sock

echo "== latency selection and hysteresis"
# Probes on proxied hosts take several seconds per cycle, so poll with a deadline
# instead of a fixed sleep. Three consecutive faster probes are required.
wait_for_host() { # wait_for_host <port> <timeout-seconds>
  local port=$1 limit=$2 t=0 h
  while [ "$t" -lt "$limit" ]; do
    h=$(insp multi "d['active_host']" 2>/dev/null)
    [[ "$h" == *":$port" ]] && return 0
    sleep 2; t=$((t+2))
  done
  return 1
}
wait_for_host $P_A 120; check "session settles on the lowest-RTT host (10 ms)" $?
switches=$(insp multi "d['switches']")
[ "$switches" -ge 1 ]; check "switch was recorded ($switches)" $?
rtts=$(insp multi "','.join(str(h['rtt_ms']) for h in d['hosts'])")
echo "INFO  per-host RTT (C,B,A): $rtts ms"

echo "== failover when the active host goes down"
out=$(curl -s -m 5 --unix-socket "$MSOCK" http://localhost/_ping)
[ "$out" = "OK" ]; check "request before the outage succeeds" $?
curl -sN -m 20 --unix-socket "$MSOCK" "http://localhost/stream?n=30" > "$WORK/inflight.txt" 2>"$WORK/inflight.err" &
INFLIGHT=$!
sleep 1
kill -9 "$PA"; wait "$PA" 2>/dev/null
wait "$INFLIGHT"; inflight_rc=$?
lines=$(grep -c '^line ' "$WORK/inflight.txt")
[ "$lines" -lt 30 ]; check "in-flight stream on the killed active host ends early (rc=$inflight_rc, $lines/30 lines)" $?
sleep 2
out=$(curl -s -m 30 --unix-socket "$MSOCK" http://localhost/_ping)
[ "$out" = "OK" ]; check "new request fails over to another host" $?
failovers=$(insp multi "d['failovers']")
[ "$failovers" -ge 1 ]; check "failover recorded ($failovers)" $?
now=$(insp multi "d['active_host']")
[[ "$now" != *":$P_A" ]]; check "active host is no longer the dead one: $now" $?

echo "== recovery: the fastest host returns and the session moves back"
start_proxy $P_A 10; PROXY_PIDS+=("$LAST_PROXY"); PA=$LAST_PROXY
wait_for_host $P_A 120; check "session returns to the 10 ms host after recovery" $?

echo "== total outage: all hosts down"
kill -9 "$PA" "$PB" "$PC" 2>/dev/null; wait "$PA" "$PB" "$PC" 2>/dev/null
curl -s -m 15 --unix-socket "$MSOCK" http://localhost/_ping > "$WORK/outage.txt"
grep -q "no ssh session" "$WORK/outage.txt"; check "request during full outage is refused with a reason (503)" $?
sleep 4
st=$(insp multi "d['state']")
[ "$st" = "failed" ]; check "tunnel is failed after retries are exhausted ($st)" $?
start_proxy $P_A 10; PROXY_PIDS+=("$LAST_PROXY"); PA=$LAST_PROXY
start_proxy $P_B 40; PROXY_PIDS+=("$LAST_PROXY"); PB=$LAST_PROXY
start_proxy $P_C 80; PROXY_PIDS+=("$LAST_PROXY"); PC=$LAST_PROXY
"$BIN" --run-dir "$RUN" wake multi >/dev/null
check "wake recovers a failed tunnel once hosts are back" $?

echo "== idle TTL (minimum 10 s)"
"$BIN" --run-dir "$RUN" create idle --host "$T:$P_A" --key "$KEY" \
  --remote-sock "$FAKE_SOCK" --idle-ttl 10 --no-verify >/dev/null
out=$(curl -s -m 5 --unix-socket "$RUN/tunnels/idle.sock" http://localhost/_ping)
[ "$out" = "OK" ]; check "request through the idle tunnel" $?
sleep 2
[ "$(insp idle "d['state']")" = "draining" ]; check "after the last stream: draining" $?
sleep 12
[ "$(insp idle "d['state']")" = "idle" ]; check "after the TTL with no streams: idle" $?

echo "== max_streams refuses the overflow with a reason"
"$BIN" --run-dir "$RUN" create cap --host "$T:$P_A" --key "$KEY" \
  --remote-sock "$FAKE_SOCK" --max-streams 2 --no-verify >/dev/null
"$BIN" --run-dir "$RUN" wake cap >/dev/null
CSOCK=$RUN/tunnels/cap.sock
CAP_PIDS=()
for i in 1 2; do
  curl -sN -m 15 --unix-socket "$CSOCK" "http://localhost/stream?n=15" >/dev/null 2>&1 &
  CAP_PIDS+=($!)
done
sleep 1
code=$(curl -s -o "$WORK/cap3.txt" -w '%{http_code}' -m 5 --unix-socket "$CSOCK" http://localhost/_ping)
[ "$code" = "503" ] && grep -q "max_streams" "$WORK/cap3.txt"
check "third concurrent stream refused with 503 and reason" $?
wait "${CAP_PIDS[@]}" 2>/dev/null

echo "== parallel uploads across tunnels"
"$BIN" --run-dir "$RUN" create up1 --host "$T:$P_A" --key "$KEY" --remote-sock "$FAKE_SOCK" --no-verify >/dev/null
"$BIN" --run-dir "$RUN" create up2 --host "$T:$P_B" --key "$KEY" --remote-sock "$FAKE_SOCK" --no-verify >/dev/null
"$BIN" --run-dir "$RUN" create up3 --host "$T:$P_C" --key "$KEY" --remote-sock "$FAKE_SOCK" --no-verify >/dev/null
for t in up1 up2 up3; do "$BIN" --run-dir "$RUN" wake $t >/dev/null; done
head -c $((20*1024*1024)) /dev/urandom > "$WORK/u.bin"
want=$(sha256sum "$WORK/u.bin" | cut -d' ' -f1)
pids=()
for i in $(seq 1 9); do
  t=up$(( (i % 3) + 1 ))
  ( curl -s -m 300 --unix-socket "$RUN/tunnels/$t.sock" -X POST --data-binary @"$WORK/u.bin" http://localhost/upload \
      | cut -d' ' -f1 > "$WORK/u$i.got" ) &
  pids+=($!)
done
wait "${pids[@]}"
ok=0; for i in $(seq 1 9); do [ "$(cat "$WORK/u$i.got")" = "$want" ] && ok=$((ok+1)); done
[ "$ok" -eq 9 ]; check "9 concurrent 20 MiB uploads across three tunnels, all intact ($ok/9)" $?

echo "== no leaked SSH connections after probes and streams"
# A fixed bound is wrong: live sessions and in-flight probes vary. Check that the count
# does not keep growing once traffic has stopped.
sleep 4
est1=$(ss -Htn state established '( sport = :2201 or sport = :2202 or sport = :2203 )' | wc -l)
sleep 12
est2=$(ss -Htn state established '( sport = :2201 or sport = :2202 or sport = :2203 )' | wc -l)
[ "$est2" -le "$((est1 + 1))" ]; check "established proxy connections do not grow ($est1 -> $est2)" $?

echo "== graceful shutdown on SIGTERM drains streams"
curl -sN -m 30 --unix-socket "$RUN/tunnels/up1.sock" "http://localhost/stream?n=8" > "$WORK/drain.txt" 2>/dev/null &
DRAIN=$!
sleep 0.5
kill -TERM "$DPID"
wait "$DRAIN"
grep -q "line 7" "$WORK/drain.txt"; check "stream in flight at SIGTERM completes" $?
wait "$DPID"; drc=$?
DPID=""
[ "$drc" -eq 0 ]; check "daemon exits 0 after draining (rc=$drc)" $?

echo
echo "RESULT: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

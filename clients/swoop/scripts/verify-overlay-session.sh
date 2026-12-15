#!/usr/bin/env bash
# Live check that the companion overlay tracks an acting session's life:
# shown when the session starts acting, gone when `swoop stop` ends it.
#
# A scripted brain makes the client type into a scratch terminal and then
# sit in a 60 s wait (the verify-e2e.sh shape). While the session runs, the
# swoop-companion layer must be up; after one `swoop stop`, the client exits
# and the layer must be gone within moments — the client signals its overlay
# child on the way out, it does not wait for the child's hold deadline.
#
# Safety is the verify-e2e.sh contract: everything is a process this script
# spawned, focus is given back and checked, teardown is by PID (and, for the
# overlay child only, by its exact binary path in cleanup).
#
#   SWOOP_BIN     swoop binary            (default clients/target/debug/swoop)
#   SWOOP_PYTHON  Python with the brain   (default: python3 when it can import websockets)
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
BIN=${SWOOP_BIN:-$ROOT/clients/target/debug/swoop}
CLASS="swoop-ovl-$$"
NS=swoop-companion
DIR=$(mktemp -d)
PIDS=()
FAIL=0

for cmd in hyprctl foot python3; do
  command -v "$cmd" >/dev/null || { echo "ABORT: $cmd is not on PATH (Omarchy ships it)"; exit 2; }
done
[ -x "$BIN" ] || { echo "ABORT: no swoop binary at $BIN (cargo build -p swoop)"; exit 2; }

PY=${SWOOP_PYTHON:-}
if [ -z "$PY" ]; then
  if python3 -c "import websockets" 2>/dev/null; then PY=python3; fi
fi
if [ -z "$PY" ]; then
  echo "SKIP  no Python with websockets (set SWOOP_PYTHON to the brain's venv); nothing was run"
  rm -rf "$DIR"
  exit 0
fi

focused() { hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("class",""))'; }
overlay_up() {
  hyprctl -j layers 2>/dev/null | python3 -c '
import json, sys
for mon in json.load(sys.stdin).values():
    for surfaces in mon["levels"].values():
        for s in surfaces:
            if s.get("namespace") == "'"$NS"'":
                print("up")
' | grep -q up
}
cleanup() {
  exec 3>&- 2>/dev/null
  for p in "${PIDS[@]:-}"; do kill -TERM "$p" 2>/dev/null; done
  sleep 0.2
  for p in "${PIDS[@]:-}"; do kill -KILL "$p" 2>/dev/null; done
  # Only this binary path, only the overlay subcommand: a companion orphaned
  # by a killed client must not outlive the check (its own hold bound would
  # end it anyway within the session's --seconds).
  pkill -TERM -f "$BIN overlay" 2>/dev/null
  sleep 0.3
  pkill -KILL -f "$BIN overlay" 2>/dev/null
  rm -rf "$DIR"
}
trap cleanup EXIT

PREV=$(hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("address",""))')
[ -n "$PREV" ] || { echo "ABORT: nothing has focus; not acting blind"; exit 2; }
if overlay_up; then
  echo "ABORT: a $NS surface is already up (another swoop session running?)"; exit 2
fi

foot -a "$CLASS" -e sh -c "stty raw -echo; cat > $DIR/out.txt" >/dev/null 2>&1 &
FOOT=$!
PIDS+=("$FOOT")
for _ in $(seq 1 50); do
  hyprctl -j clients 2>/dev/null | grep -q "$CLASS" && break
  sleep 0.1
done
hyprctl dispatch "hl.dsp.focus({window=\"address:$PREV\"})" >/dev/null 2>&1
sleep 0.4
if [ "$(focused)" = "$CLASS" ]; then
  echo "ABORT: scratch window holds focus; sending nothing"; exit 2
fi

printf 'type "Swoop1"\nwait 60000\ndone "typed"\n' > "$DIR/script.txt"

mkfifo "$DIR/stdin"
exec 3<>"$DIR/stdin"
FREEFALL_FAKE_SCRIPT_FILE=$DIR/script.txt PYTHONPATH=$ROOT/src \
  "$PY" "$ROOT/clients/scripts/fake_brain.py" --provider fake:scripted --data-dir "$DIR/brain" \
  < "$DIR/stdin" > "$DIR/brain.out" 2> "$DIR/brain.err" &
PIDS+=($!)
PORT=""
for _ in $(seq 1 100); do
  PORT=$(sed -n 's/^PORT \([0-9]*\)$/\1/p' "$DIR/brain.out" 2>/dev/null | head -1)
  [ -n "$PORT" ] && break
  sleep 0.1
done
if [ -z "$PORT" ]; then
  echo "SKIP  the brain did not start: $(tail -2 "$DIR/brain.err")"
  exit 0
fi

echo "== the companion is up while the session acts, and gone after stop"
echo "brain on :$PORT, target $CLASS (focus stays on $(focused))"
env -u SWOOP_NO_OVERLAY "$BIN" --brain "ws://127.0.0.1:$PORT/v1/session" --mode background \
  --private "$CLASS" --text "type into the window" --seconds 30 \
  > "$DIR/client.out" 2> "$DIR/client.err" &
CLIENT=$!
PIDS+=("$CLIENT")

# Session is acting (text landed, now in the 60 s wait): companion must show.
for _ in $(seq 1 100); do
  [ "$(cat "$DIR/out.txt" 2>/dev/null)" = "Swoop1" ] && break
  sleep 0.1
done
if [ "$(cat "$DIR/out.txt" 2>/dev/null)" != "Swoop1" ]; then
  echo "  FAIL  session typed [$(cat "$DIR/out.txt" 2>/dev/null)] (want [Swoop1]); companion check meaningless"; FAIL=1
  sed 's/^/    client: /' "$DIR/client.err"
fi
UP=""
for _ in $(seq 1 50); do
  overlay_up && UP=1 && break
  sleep 0.1
done
if [ -n "$UP" ]; then
  echo "  PASS  $NS surface is up during the acting session"
else
  echo "  FAIL  no $NS surface during the session"; FAIL=1
  sed 's/^/    client: /' "$DIR/client.err"
fi
if grep -q "overlay: companion" "$DIR/client.err"; then
  echo "  PASS  client logged the companion spawn"
else
  echo "  FAIL  no companion spawn line in client output"; FAIL=1
fi
if [ "$(focused)" = "$CLASS" ]; then
  echo "  FAIL  target took focus"; FAIL=1
else
  echo "  PASS  focus stayed on $(focused)"
fi

T0=$(date +%s%N)
"$BIN" stop >/dev/null 2>&1
for _ in $(seq 1 50); do kill -0 "$CLIENT" 2>/dev/null || break; sleep 0.1; done
T1=$(date +%s%N)
LAT_MS=$(( (T1 - T0) / 1000000 ))
if kill -0 "$CLIENT" 2>/dev/null; then
  echo "  FAIL  swoop stop did not end the session"; FAIL=1
  kill -TERM "$CLIENT" 2>/dev/null
else
  wait "$CLIENT"; RC=$?
  GONE=""
  for _ in $(seq 1 30); do
    overlay_up || { GONE=1; break; }
    sleep 0.1
  done
  if [ "$RC" = 0 ] && [ -n "$GONE" ]; then
    echo "  PASS  stop ended the session in ${LAT_MS} ms and the companion went with it (rc=$RC)"
  else
    echo "  FAIL  rc=$RC companion_after_stop=$(overlay_up && echo still-up || echo gone)"; FAIL=1
  fi
fi

[ "$FAIL" = 0 ] && echo "All checks passed: the companion tracks the acting session's life."
exit "$FAIL"

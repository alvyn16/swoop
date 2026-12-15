#!/usr/bin/env bash
# Live end-to-end check of the keyboard acting path, with a scripted brain:
#
#   session -> plan -> post -> Hyprland injection into a window that never
#   had focus, then `swoop stop` ends the session while it sits in a long
#   `wait` (the case that used to swallow the stop until the wait finished).
#
# `scripts/verify-input.sh` proves the mechanism (`swoop type`); this proves
# the whole path a real task takes: the brain plans `type ...`, the client
# captures the target privately and posts it, and one stop request ends the
# session promptly.
#
# The plan deliberately has no `press return`: with the brain this repo ships,
# a plain Return (or spaced plain text) lands on the safety gate's
# unknown-focus floor, asks for confirmation, and a headless client denies —
# the task stops. Return after an element type (`type #N`, then
# `press return`) is the working idiom, and `scripts/verify-ax.sh` proves it.
# See the FORK.md finding. The terminal here is in raw mode so the typed text
# lands in the file without needing that Return.
#
# Everything here is a window this script spawned. Focus is given back to
# whatever had it before anything is sent, the script refuses to run if the
# scratch window ends up focused, and teardown kills PIDs: it never issues a
# window-close dispatch (a selector-based close could catch windows this
# script does not own).
#
# Needs a Python that can run the brain (`clients/scripts/fake_brain.py`),
# i.e. one with `websockets` and this repo's `src/` on the path. Without one
# the check SKIPs before spawning anything:
#
#   SWOOP_BIN     swoop binary           (default clients/target/debug/swoop)
#   SWOOP_PYTHON  Python with the brain  (default: python3 when it can import websockets)
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
BIN=${SWOOP_BIN:-$ROOT/clients/target/debug/swoop}
CLASS="swoop-e2e-$$"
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
cleanup() {
  exec 3>&- 2>/dev/null
  for p in "${PIDS[@]:-}"; do kill -TERM "$p" 2>/dev/null; done
  sleep 0.2
  for p in "${PIDS[@]:-}"; do kill -KILL "$p" 2>/dev/null; done
  rm -rf "$DIR"
}
trap cleanup EXIT

PREV=$(hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("address",""))')
[ -n "$PREV" ] || { echo "ABORT: nothing has focus; not typing blind"; exit 2; }

# Raw mode: typed bytes reach the file at once, no Return needed to flush
# the terminal's line buffer (see the header for why the plan has no Return).
foot -a "$CLASS" -e sh -c "stty raw -echo; cat > $DIR/out.txt" >/dev/null 2>&1 &
FOOT=$!
PIDS+=("$FOOT")
for _ in $(seq 1 50); do
  hyprctl -j clients 2>/dev/null | grep -q "$CLASS" && break
  sleep 0.1
done
# foot maps with focus; give it straight back.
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

echo "== a scripted brain types into a window that never has focus, then stop ends a 60 s wait"
echo "brain on :$PORT, target $CLASS (focus stays on $(focused))"
"$BIN" --brain "ws://127.0.0.1:$PORT/v1/session" --mode background \
  --private "$CLASS" --text "type into the window" --seconds 30 \
  > "$DIR/client.out" 2> "$DIR/client.err" &
CLIENT=$!
PIDS+=("$CLIENT")

WANT='Swoop1'
for _ in $(seq 1 80); do
  [ "$(cat "$DIR/out.txt" 2>/dev/null)" = "$WANT" ] && break
  sleep 0.1
done
GOT=$(cat "$DIR/out.txt" 2>/dev/null)
if [ "$GOT" = "$WANT" ]; then
  echo "  PASS  session typed [$WANT] into $CLASS (never focused)"
else
  echo "  FAIL  session typed [$GOT] (want [$WANT])"; FAIL=1
  sed 's/^/    client: /' "$DIR/client.err"
fi

if [ "$(focused)" = "$CLASS" ]; then
  echo "  FAIL  target took focus"; FAIL=1
else
  echo "  PASS  focus stayed on $(focused)"
fi

T0=$(date +%s%N)
"$BIN" stop
for _ in $(seq 1 50); do kill -0 "$CLIENT" 2>/dev/null || break; sleep 0.1; done
T1=$(date +%s%N)
LAT_MS=$(( (T1 - T0) / 1000000 ))
if kill -0 "$CLIENT" 2>/dev/null; then
  echo "  FAIL  swoop stop did not end the session during the wait"; FAIL=1
  kill -TERM "$CLIENT" 2>/dev/null
else
  wait "$CLIENT"; RC=$?
  if grep -q "stopped: Esc pressed twice" "$DIR/client.out" && [ "$RC" = 0 ] && [ "$LAT_MS" -lt 1500 ]; then
    echo "  PASS  one 'swoop stop' ended the session during a 60 s wait in ${LAT_MS} ms (rc=$RC)"
  else
    echo "  FAIL  stop after ${LAT_MS} ms, exit rc=$RC"; FAIL=1
    sed 's/^/    client: /' "$DIR/client.err"
  fi
fi

[ "$FAIL" = 0 ] && echo "All checks passed: brain, private capture, keyboard injection and stop work end to end."
exit "$FAIL"

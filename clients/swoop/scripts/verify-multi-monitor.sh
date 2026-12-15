#!/usr/bin/env bash
# Live check of multi-monitor capture/display selection:
#
# With a scratch terminal on the SECOND output, a private background
# session must still see and act on it. The core session always asks for
# display 1, so swoop orders the target window's monitor first in its
# display list; without that, plan_capture intersects the target's rect
# (on monitor 2) with display 1's bounds (monitor 1), finds nothing, and
# no frame is ever sent — the typed proof text would never land.
#
# On a one-monitor machine this script creates a temporary headless output
# (hyprctl output create headless — no physical display involved), puts the
# scratch terminal on it, and removes the output afterwards. On a machine
# that already has two outputs it uses the second and removes nothing.
#
# Safety: the user's own window keeps/regains focus throughout (the second
# monitor is focused only long enough to spawn the scratch terminal);
# teardown kills only this script's PIDs and removes only an output it
# created.
#
#   SWOOP_BIN     swoop binary            (default clients/target/debug/swoop)
#   SWOOP_PYTHON  Python with the brain   (default: python3 when it can import websockets)
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
BIN=${SWOOP_BIN:-$ROOT/clients/target/debug/swoop}
CLASS="swoop-mm-$$"
DIR=$(mktemp -d)
PIDS=()
FAIL=0
CREATED=""
SECOND=""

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

monitors_json() { hyprctl -j monitors 2>/dev/null; }
mon_count() { monitors_json | python3 -c 'import json,sys; print(len(json.load(sys.stdin)))'; }
mon_name() { monitors_json | python3 -c 'import json,sys; print(json.load(sys.stdin)['"$1"']["name"])'; }
mon_id() { monitors_json | python3 -c 'import json,sys; print(json.load(sys.stdin)['"$1"']["id"])'; }
active_addr() { hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("address",""))'; }
cleanup() {
  exec 3>&- 2>/dev/null
  for p in "${PIDS[@]:-}"; do kill -TERM "$p" 2>/dev/null; done
  sleep 0.2
  for p in "${PIDS[@]:-}"; do kill -KILL "$p" 2>/dev/null; done
  if [ -n "$CREATED" ]; then
    hyprctl output remove "$SECOND" >/dev/null 2>&1
    sleep 0.5
  fi
  [ -n "${USER_PREV:-}" ] && hyprctl dispatch "hl.dsp.focus({window=\"address:$USER_PREV\"})" >/dev/null 2>&1
  rm -rf "$DIR"
}
trap cleanup EXIT

USER_PREV=$(active_addr)
[ -n "$USER_PREV" ] || { echo "ABORT: nothing has focus; not acting blind"; exit 2; }

echo "== target window on the second output still captures and acts"
BASE_N=$(mon_count)
if [ "$BASE_N" -ge 2 ]; then
  SECOND=$(mon_name 1)
  echo "using existing second monitor $SECOND"
else
  hyprctl output create headless >/dev/null 2>&1
  for _ in $(seq 1 30); do [ "$(mon_count)" -ge 2 ] && break; sleep 0.2; done
  if [ "$(mon_count)" -lt 2 ]; then
    echo "SKIP  could not create a headless output (hyprctl output create headless)"
    exit 0
  fi
  SECOND=$(mon_name 1)
  CREATED=1
  echo "created temporary headless output $SECOND"
fi
SECOND_ID=$(mon_id 1)
echo "second output: $SECOND (hyprctl id $SECOND_ID)"

# Put the scratch terminal on the second output: focus that monitor, spawn
# (new windows land on the focused monitor), then hand focus straight back.
hyprctl dispatch "hl.dsp.focus({monitor=\"$SECOND\"})" >/dev/null 2>&1
sleep 0.5
foot -a "$CLASS" -e sh -c "stty raw -echo; cat > $DIR/out.txt" >/dev/null 2>&1 &
FOOT=$!
PIDS+=("$FOOT")
for _ in $(seq 1 50); do
  hyprctl -j clients 2>/dev/null | grep -q "$CLASS" && break
  sleep 0.1
done
sleep 0.5
hyprctl dispatch "hl.dsp.focus({window=\"address:$USER_PREV\"})" >/dev/null 2>&1
sleep 0.4
WIN_MON=$(hyprctl -j clients 2>/dev/null | python3 -c '
import json, sys
print(next((c.get("monitor") for c in json.load(sys.stdin) if c.get("class") == "'"$CLASS"'"), "?"))')
if [ "$WIN_MON" != "$SECOND_ID" ]; then
  echo "ABORT: scratch window is on monitor $WIN_MON, expected second output id $SECOND_ID (placement failed)"
  exit 2
fi
echo "  scratch terminal placed on $SECOND; focus back on the user's window"

printf 'type "Swoop1"\nwait 800\ndone "typed"\n' > "$DIR/script.txt"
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

env -u SWOOP_NO_OVERLAY "$BIN" --brain "ws://127.0.0.1:$PORT/v1/session" --mode background \
  --private "$CLASS" --text "type into the window on the other screen" --seconds 30 \
  > "$DIR/client.out" 2> "$DIR/client.err" &
CLIENT=$!
PIDS+=("$CLIENT")

for _ in $(seq 1 125); do
  [ "$(cat "$DIR/out.txt" 2>/dev/null)" = "Swoop1" ] && break
  sleep 0.2
done
if [ "$(cat "$DIR/out.txt" 2>/dev/null)" = "Swoop1" ] \
  && grep -q "sharing only the windows of $CLASS" "$DIR/client.err"; then
  echo "  PASS  session captured and typed on the second output (display selection works)"
else
  echo "  FAIL  typed [$(cat "$DIR/out.txt" 2>/dev/null)] (want [Swoop1])"; FAIL=1
  sed 's/^/    client: /' "$DIR/client.err" | head -8
fi

for _ in $(seq 1 50); do kill -0 "$CLIENT" 2>/dev/null || break; sleep 0.1; done
if kill -0 "$CLIENT" 2>/dev/null; then
  "$BIN" stop >/dev/null 2>&1
  for _ in $(seq 1 50); do kill -0 "$CLIENT" 2>/dev/null || break; sleep 0.1; done
fi
if kill -0 "$CLIENT" 2>/dev/null; then
  echo "  FAIL  client still running after task/stop"; FAIL=1
  kill -TERM "$CLIENT" 2>/dev/null
else
  wait "$CLIENT"; RC=$?
  echo "  client exited rc=$RC"
fi
if [ "$(active_addr)" = "$USER_PREV" ]; then
  echo "  PASS  focus stayed on the user's window throughout"
else
  echo "  FAIL  focus ended elsewhere ($(active_addr))"; FAIL=1
fi

[ "$FAIL" = 0 ] && echo "All checks passed: private capture and acting work on a non-first monitor."
exit "$FAIL"

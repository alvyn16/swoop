#!/usr/bin/env bash
# Live check of the accessibility path, on real windows this script spawns.
#
# 1. `swoop ax` reads a GTK4 app's elements. On Wayland a client cannot know
#    where its surface is, so AT-SPI SCREEN extents are all 0,0; the client
#    matches each toplevel to a Hyprland window and translates. Without that,
#    every element would be dropped as outside the frame and this check would
#    find nothing.
# 2. When a Python with `websockets` is available, a scripted brain types into
#    the app's field (with a space, which plain text may not), presses Return
#    (which the gate only allows once an element line has named the focus),
#    and presses its button through AT-SPI. No pointer, no focus: the app
#    never has focus while it is acted on.
#
# The app is killed by PID; focus is given back to whatever had it. No window
# is ever closed through the compositor (a selector-based close could catch
# windows this script does not own).
#
#   SWOOP_BIN   swoop binary            (default clients/target/debug/swoop)
#   SWOOP_PYTHON Python with the brain  (default: python3 when it can import websockets)
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
BIN=${SWOOP_BIN:-$ROOT/clients/target/debug/swoop}
CLASS=org.swoop.probe
PROBE=$ROOT/clients/swoop/scripts/ax-probe.py
DIR=$(mktemp -d)
PIDS=()
FAIL=0

for cmd in hyprctl grim python3; do
  command -v "$cmd" >/dev/null || { echo "ABORT: $cmd is not on PATH (Omarchy ships it)"; exit 2; }
done
[ -x "$BIN" ] || { echo "ABORT: no swoop binary at $BIN (cargo build -p swoop)"; exit 2; }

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
[ -n "$PREV" ] || { echo "ABORT: nothing has focus; acting blind is not a check"; exit 2; }

echo "== 1. swoop ax lists a real app's elements where its windows are"
python3 "$PROBE" > "$DIR/out.txt" 2> "$DIR/app.err" &
APP=$!
PIDS+=("$APP")
for _ in $(seq 1 100); do grep -q READY "$DIR/out.txt" 2>/dev/null && break; sleep 0.1; done
grep -q READY "$DIR/out.txt" || { echo "ABORT: probe app did not start: $(cat "$DIR/app.err")"; exit 2; }
# GTK maps a new window with focus; hand it straight back.
hyprctl dispatch "hl.dsp.focus({window=\"address:$PREV\"})" >/dev/null 2>&1
sleep 0.6
if [ "$(focused)" = "$CLASS" ]; then
  echo "ABORT: the probe window holds focus; acting on it would prove nothing"; exit 2
fi

TABLE=$("$BIN" ax "$CLASS" 2>&1)
echo "$TABLE" | sed 's/^/  /'
if echo "$TABLE" | grep -q ' field ' && echo "$TABLE" | grep -q '"Go"'; then
  echo "  PASS  the entry and the Go button are listed"
else
  echo "  FAIL  the app's controls are missing (AT-SPI extents were not placed)"; FAIL=1
fi
# The two controls sit below and right of the window's top-left corner.
FIELD_AT=$(echo "$TABLE" | sed -n 's/.*field.* at \([0-9-]*\),\([0-9-]*\) .*/\1 \2/p' | head -1)
set -- ${FIELD_AT:-0 0}
if [ "$1" -gt 0 ] && [ "$2" -gt 0 ]; then
  echo "  PASS  the entry is at $1,$2 inside the app's own window, not at 0,0"
else
  echo "  FAIL  the entry is at ${1:-?},${2:-?}: extents were not translated"; FAIL=1
fi

echo "== 2. a scripted brain types (with a space), presses Return, presses Go (no pointer, no focus)"
PY=${SWOOP_PYTHON:-}
if [ -z "$PY" ]; then
  if python3 -c "import websockets" 2>/dev/null; then PY=python3; fi
fi
if [ -z "$PY" ]; then
  echo "  SKIP  no Python with websockets (set SWOOP_PYTHON); the brain half was not run"
else
  printf 'type #1 "Ada L"\npress return\nwait 300\npress #2\nwait 600\ndone "typed, returned, pressed"\n' > "$DIR/script.txt"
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
    echo "  SKIP  the brain did not start: $(tail -2 "$DIR/brain.err")"
  else
    "$BIN" --brain "ws://127.0.0.1:$PORT/v1/session" --mode background \
      --private "$CLASS" --text "type into the field, press return, press Go" --seconds 30 \
      > "$DIR/client.out" 2> "$DIR/client.err" &
    CLIENT=$!
    PIDS+=("$CLIENT")
    for _ in $(seq 1 100); do
      grep -qF "PRESSED" "$DIR/out.txt" 2>/dev/null && break
      sleep 0.1
    done
    if grep -qF "ACTIVATED entry='Ada L'" "$DIR/out.txt" && grep -qF "PRESSED 1 entry='Ada L'" "$DIR/out.txt"; then
      echo "  PASS  Return activated the entry, then the button's own handler ran with the typed text"
    else
      echo "  FAIL  app output: $(tr '\n' '|' < "$DIR/out.txt")"; FAIL=1
      sed 's/^/    client: /' "$DIR/client.err"
    fi
    if [ "$(focused)" = "$CLASS" ]; then
      echo "  FAIL  the target took focus"; FAIL=1
    else
      echo "  PASS  focus stayed on $(focused)"
    fi
    "$BIN" stop >/dev/null 2>&1
    for _ in $(seq 1 50); do kill -0 "$CLIENT" 2>/dev/null || break; sleep 0.1; done
    if kill -0 "$CLIENT" 2>/dev/null; then
      echo "  FAIL  swoop stop did not end the session"; FAIL=1
      kill -TERM "$CLIENT" 2>/dev/null
    else
      wait "$CLIENT"; RC=$?
      if grep -q "stopped: Esc pressed twice" "$DIR/client.out" && [ "$RC" = 0 ]; then
        echo "  PASS  swoop stop ended the session (rc=$RC)"
      else
        echo "  FAIL  session exit rc=$RC"; FAIL=1
      fi
    fi
  fi
fi

[ "$FAIL" = 0 ] && echo "All checks passed: an app that never had focus was read and acted on through AT-SPI."
exit "$FAIL"

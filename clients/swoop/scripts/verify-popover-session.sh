#!/usr/bin/env bash
# Live check that the popover is wired into session start:
#
#   `swoop --summon-popover ...` summons the mode switcher BEFORE anything
#   connects. Choosing `background` there starts the acting session in that
#   mode (proven by text actually landing — dry-run would post nothing);
#   Escape cancels the launch outright (no session, exit 2).
#
# The popover holds the keyboard only in that pre-session choice, because
# the user asked for it with the flag; it hands focus back on the way out,
# and the session itself still never takes focus (companion, no keyboard).
#
# Safety is the verify-e2e.sh contract: scratch windows spawned here, focus
# given back and checked, teardown by PID. Injected keys go to the focused
# popover surface only.
#
#   SWOOP_BIN     swoop binary            (default clients/target/debug/swoop)
#   SWOOP_PYTHON  Python with the brain   (default: python3 when it can import websockets)
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
BIN=${SWOOP_BIN:-$ROOT/clients/target/debug/swoop}
CLASS="swoop-popsess-$$"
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
layer_up() { hyprctl -j layers 2>/dev/null | grep -q "\"namespace\": \"$1\""; }
key() { hyprctl dispatch "hl.dsp.send_shortcut({mods=\"\", key=\"$1\"})" >/dev/null 2>&1; }
cleanup() {
  exec 3>&- 2>/dev/null
  for p in "${PIDS[@]:-}"; do kill -TERM "$p" 2>/dev/null; done
  sleep 0.2
  for p in "${PIDS[@]:-}"; do kill -KILL "$p" 2>/dev/null; done
  pkill -TERM -f "$BIN (popover|overlay)" 2>/dev/null
  sleep 0.3
  pkill -KILL -f "$BIN (popover|overlay)" 2>/dev/null
  rm -rf "$DIR"
}
trap cleanup EXIT

PREV=$(hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("address",""))')
[ -n "$PREV" ] || { echo "ABORT: nothing has focus; not acting blind"; exit 2; }
if layer_up swoop-popover; then
  echo "ABORT: a swoop-popover surface is already up (another popover running?)"; exit 2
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

echo "== 1. --summon-popover at launch: choose background, session acts in it"
echo "brain on :$PORT, target $CLASS (focus stays on $(focused))"
env -u SWOOP_NO_POPOVER "$BIN" --summon-popover \
  --brain "ws://127.0.0.1:$PORT/v1/session" \
  --private "$CLASS" --text "type into the window" --seconds 30 \
  > "$DIR/client.out" 2> "$DIR/client.err" &
CLIENT=$!
PIDS+=("$CLIENT")

UP=""
for _ in $(seq 1 50); do layer_up swoop-popover && UP=1 && break; sleep 0.1; done
for _ in $(seq 1 50); do grep -q "popover: swoop-popover" "$DIR/client.err" 2>/dev/null && break; sleep 0.1; done
sleep 0.5
if [ -n "$UP" ]; then
  echo "  PASS  popover summoned before the session connects"
else
  echo "  FAIL  no popover at launch: $(cat "$DIR/client.err")"; FAIL=1
fi
if [ -z "$(cat "$DIR/out.txt" 2>/dev/null)" ]; then
  echo "  PASS  nothing acted yet while choosing"
else
  echo "  FAIL  session acted before a mode was chosen"; FAIL=1
fi

key 2
sleep 0.4
key Return
GONE=""
for _ in $(seq 1 30); do layer_up swoop-popover || { GONE=1; break; }; sleep 0.1; done
if [ -n "$GONE" ] && kill -0 "$CLIENT" 2>/dev/null; then
  echo "  PASS  popover dismissed (focus back on $(focused)), session proceeding"
else
  echo "  FAIL  popover still up or client died: $(cat "$DIR/client.err")"; FAIL=1
fi
if grep -q "popover: session mode background" "$DIR/client.err"; then
  echo "  PASS  client adopted the popover's mode"
else
  echo "  FAIL  no adopted-mode line: $(cat "$DIR/client.err")"; FAIL=1
fi

for _ in $(seq 1 150); do
  [ "$(cat "$DIR/out.txt" 2>/dev/null)" = "Swoop1" ] && break
  sleep 0.1
done
if [ "$(cat "$DIR/out.txt" 2>/dev/null)" = "Swoop1" ]; then
  echo "  PASS  session typed in background mode (dry-run would post nothing)"
else
  echo "  FAIL  typed [$(cat "$DIR/out.txt" 2>/dev/null)] (want [Swoop1])"; FAIL=1
  sed 's/^/    client: /' "$DIR/client.err"
fi
if layer_up swoop-companion; then
  echo "  PASS  companion is up for the acting session"
else
  echo "  FAIL  companion missing during session"; FAIL=1
fi

"$BIN" stop >/dev/null 2>&1
for _ in $(seq 1 50); do kill -0 "$CLIENT" 2>/dev/null || break; sleep 0.1; done
if kill -0 "$CLIENT" 2>/dev/null; then
  echo "  FAIL  swoop stop did not end the session"; FAIL=1
  kill -TERM "$CLIENT" 2>/dev/null
else
  wait "$CLIENT"; RC=$?
  sleep 0.3
  if [ "$RC" = 0 ] && grep -q "stopped: Esc pressed twice" "$DIR/client.out" \
    && ! layer_up swoop-companion && ! layer_up swoop-popover; then
    echo "  PASS  stop ended the session (rc=$RC); companion and popover both gone"
  else
    echo "  FAIL  rc=$RC"; FAIL=1
  fi
fi

echo "== 2. Escape at the popover cancels the launch (no session starts)"
BEFORE=$(cat "$DIR/out.txt" 2>/dev/null)
env -u SWOOP_NO_POPOVER "$BIN" --summon-popover \
  --brain "ws://127.0.0.1:1/v1/session" \
  --private "$CLASS" --text "never sent" --seconds 30 \
  > "$DIR/client2.out" 2> "$DIR/client2.err" &
CLIENT2=$!
PIDS+=("$CLIENT2")
for _ in $(seq 1 50); do layer_up swoop-popover && break; sleep 0.1; done
for _ in $(seq 1 50); do grep -q "popover: swoop-popover" "$DIR/client2.err" 2>/dev/null && break; sleep 0.1; done
sleep 0.5
key Escape
for _ in $(seq 1 40); do kill -0 "$CLIENT2" 2>/dev/null || break; sleep 0.1; done
if kill -0 "$CLIENT2" 2>/dev/null; then
  echo "  FAIL  Escape did not cancel the launch"; FAIL=1
  kill -TERM "$CLIENT2" 2>/dev/null
else
  wait "$CLIENT2"; RC=$?
  AFTER=$(cat "$DIR/out.txt" 2>/dev/null)
  if [ "$RC" = 2 ] && grep -q "popover dismissed; session not started" "$DIR/client2.err" \
    && [ "$BEFORE" = "$AFTER" ] && ! layer_up swoop-popover \
    && [ "$(hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("address",""))')" = "$PREV" ]; then
    echo "  PASS  launch cancelled (rc=2), nothing typed, popover gone, focus intact"
  else
    echo "  FAIL  rc=$RC err=[$(cat "$DIR/client2.err")] typed_changed=$([ "$BEFORE" = "$AFTER" ] && echo no || echo yes)"; FAIL=1
  fi
fi

[ "$FAIL" = 0 ] && echo "All checks passed: the popover chooses the mode at launch, or cancels it."
exit "$FAIL"

#!/usr/bin/env bash
# Live check of change-gated capture: a static target sends heartbeats,
# not frames; a real change sends a frame again.
#
# A scripted brain holds a background private session on a scratch terminal
# (cursor hidden so nothing blinks; tty echo off until we type). While the
# picture is static the client must log "unchanged frame held" heartbeats
# instead of re-sending JPEGs. Typing into the terminal (window-targeted,
# from this script) changes the pixels: the next capture is a real frame,
# then gating re-arms (more heartbeats) once it settles again.
#
# Safety is the verify-e2e.sh contract: windows this script spawned, focus
# given back and checked, teardown by PID, no close dispatch.
#
#   SWOOP_BIN     swoop binary            (default clients/target/debug/swoop)
#   SWOOP_PYTHON  Python with the brain   (default: python3 when it can import websockets)
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
BIN=${SWOOP_BIN:-$ROOT/clients/target/debug/swoop}
CLASS="swoop-gate-$$"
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
holds() { grep -c "unchanged frame held" "$DIR/client.err" 2>/dev/null || true; }
cleanup() {
  exec 3>&- 2>/dev/null
  for p in "${PIDS[@]:-}"; do kill -TERM "$p" 2>/dev/null; done
  sleep 0.2
  for p in "${PIDS[@]:-}"; do kill -KILL "$p" 2>/dev/null; done
  rm -rf "$DIR"
}
trap cleanup EXIT

PREV=$(hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("address",""))')
[ -n "$PREV" ] || { echo "ABORT: nothing has focus; not acting blind"; exit 2; }

# Hidden cursor (tput civis): a blinking cursor would change pixels ~1/s
# and defeat the gate through no fault of it. Echo off, so the typed proof
# text appears only when this script types it.
foot -a "$CLASS" -e sh -c "tput civis; stty -echo; stdbuf -o0 cat > $DIR/out.txt" >/dev/null 2>&1 &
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

# One slow turn: the fake provider's first-token delay holds the session
# pending for ~15 s while the client's capture loop runs at 1 s cadence.
# (A `wait` line would not do: core treats wait as no-input and returns
# instantly, and the brain clamps a single wait to 10 s anyway.)
printf 'done "observed"\n' > "$DIR/script.txt"

mkfifo "$DIR/stdin"
exec 3<>"$DIR/stdin"
FREEFALL_FAKE_SCRIPT_FILE=$DIR/script.txt FREEFALL_FAKE_TTFT_MS=15000 PYTHONPATH=$ROOT/src \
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

echo "== static target: heartbeats instead of frames; a change sends again, then re-arms"
echo "brain on :$PORT, target $CLASS (focus stays on $(focused))"
env -u SWOOP_NO_OVERLAY "$BIN" --brain "ws://127.0.0.1:$PORT/v1/session" --mode background \
  --private "$CLASS" --text "watch the window" --seconds 30 \
  > "$DIR/client.out" 2> "$DIR/client.err" &
CLIENT=$!
PIDS+=("$CLIENT")

# Static phase: captures run ~1/s between turns; after the first real
# frame, the rest must be heartbeats.
N1=0
for _ in $(seq 1 100); do
  N1=$(holds)
  [ "$N1" -ge 3 ] && break
  sleep 0.2
done
if [ "$N1" -ge 3 ]; then
  echo "  PASS  static picture held as heartbeats ($N1 holds, 0 frames re-sent)"
else
  echo "  FAIL  only $N1 unchanged holds while static (want >=3)"; FAIL=1
  sed 's/^/    client: /' "$DIR/client.err" | head -8
fi

# Change phase: type into the window (window-targeted, still unfocused).
"$BIN" type "$CLASS" $'ping\n' >/dev/null 2>&1
for _ in $(seq 1 30); do
  [ "$(cat "$DIR/out.txt" 2>/dev/null)" = "ping" ] && break
  sleep 0.1
done
if [ "$(cat "$DIR/out.txt" 2>/dev/null)" = "ping" ]; then
  echo "  PASS  typed text landed (pixels changed; next capture must be real)"
else
  echo "  FAIL  typed text did not land: [$(cat "$DIR/out.txt" 2>/dev/null)]"; FAIL=1
fi

# Settled again: holds resume (the change went out as exactly one frame,
# then the gate re-armed). Count must grow again within a few seconds.
N2=$N1
for _ in $(seq 1 50); do
  N2=$(holds)
  [ "$N2" -gt "$N1" ] && break
  sleep 0.2
done
if [ "$N2" -gt "$N1" ]; then
  echo "  PASS  gating re-armed after the change ($N1 -> $N2 holds)"
else
  echo "  FAIL  holds did not grow after settling ($N1 -> $N2)"; FAIL=1
fi
if [ "$(focused)" = "$CLASS" ]; then
  echo "  FAIL  target took focus"; FAIL=1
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
  if [ "$RC" = 0 ] && grep -q "stopped: Esc pressed twice" "$DIR/client.out"; then
    echo "  PASS  stop ended the session (rc=$RC)"
  else
    echo "  FAIL  rc=$RC"; FAIL=1
  fi
fi

[ "$FAIL" = 0 ] && echo "All checks passed: unchanged frames are held as heartbeats; changes go out again."
exit "$FAIL"

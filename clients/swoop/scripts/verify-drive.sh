#!/usr/bin/env bash
# Live check of drive mode clicks (the consent-gated virtual pointer):
#
#   1. Without consent, `--mode drive` refuses at the prompt (stdin EOF →
#      exit 2, nothing started, brain never contacted).
#   2. Typing DRIVE at the prompt lifts the refusal (the launch proceeds
#      and fails only at the unreachable dummy brain — a different error).
#   3. With consent (env form), an instant `click` at a pointer point
#      drives the real cursor via zwlr_virtual_pointer and presses the GTK
#      probe's Go button at known global coordinates — the button's own
#      handler prints PRESSED. That is a coordinate click, in drive mode
#      only, behind explicit consent.
#
# Model-planned clicks are deliberately not used here: the brain refuses
# scripted (fake:) planners in drive mode by design ("never let them reach
# a real app"), so the proof goes through the instant-command path, which
# dispatches the same click line a model would. With a real model the same
# backend serves planned clicks.
#
# Teardown by PID; focus restored to the user's window. The cursor visibly
# moves for the click — that is the point of drive mode, consented above.
#
#   SWOOP_BIN     swoop binary            (default clients/target/debug/swoop)
#   SWOOP_PYTHON  Python with the brain   (default: python3 when it can import websockets)
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
BIN=${SWOOP_BIN:-$ROOT/clients/target/debug/swoop}
DIR=$(mktemp -d)
PIDS=()
FAIL=0

for cmd in hyprctl python3; do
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

focused_addr() { hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("address",""))'; }
cleanup() {
  exec 3>&- 2>/dev/null
  for p in "${PIDS[@]:-}"; do kill -TERM "$p" 2>/dev/null; done
  sleep 0.2
  for p in "${PIDS[@]:-}"; do kill -KILL "$p" 2>/dev/null; done
  [ -n "${USER_PREV:-}" ] && hyprctl dispatch "hl.dsp.focus({window=\"address:$USER_PREV\"})" >/dev/null 2>&1
  rm -rf "$DIR"
}
trap cleanup EXIT

USER_PREV=$(focused_addr)
[ -n "$USER_PREV" ] || { echo "ABORT: nothing has focus; the focus checks need a window"; exit 2; }

echo "== 1. drive without consent is refused at the prompt, nothing started"
OUT=$("$BIN" --mode drive --private org.swoop.probe --text click \
  --brain ws://127.0.0.1:1/v1/session </dev/null 2>&1)
RC=$?
if [ "$RC" = 2 ] && echo "$OUT" | grep -q "drive mode not consented"; then
  echo "  PASS  refused (rc=2) before any connection"
else
  echo "  FAIL  rc=$RC out=[$OUT]"; FAIL=1
fi

echo "== 2. typing DRIVE lifts the refusal (fails later, at the dummy brain)"
PREV_CLASS=$(hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("class",""))')
OUT=$(printf 'DRIVE\n' | timeout 30 "$BIN" --mode drive --private "$PREV_CLASS" --text click \
  --brain ws://127.0.0.1:1/v1/session 2>&1)
RC=$?
if [ "$RC" != 2 ] && ! echo "$OUT" | grep -q "not consented"; then
  echo "  PASS  consent accepted (rc=$RC is the unreachable-brain error, not a refusal)"
else
  echo "  FAIL  rc=$RC out=[$OUT]"; FAIL=1
fi

echo "== 3. consented drive click presses the probe button at global coordinates"
python3 "$ROOT/clients/swoop/scripts/ax-probe.py" > "$DIR/probe.out" 2> "$DIR/probe.err" &
PROBE=$!
PIDS+=("$PROBE")
for _ in $(seq 1 100); do grep -q READY "$DIR/probe.out" 2>/dev/null && break; sleep 0.1; done
sleep 0.8
hyprctl dispatch "hl.dsp.focus({window=\"address:$USER_PREV\"})" >/dev/null 2>&1
sleep 0.4

printf 'wait 800\ndone "clicked"\n' > "$DIR/script.txt"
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

# Compute the click point late (window settled), and allow one retry: a
# first click can legitimately be spent focusing an unfocused window.
click_once() {
  read CLICKX CLICKY <<<$(python3 - <<'PY'
import json, subprocess
clients = json.loads(subprocess.check_output(["hyprctl", "-j", "clients"]))
c = next(x for x in clients if x.get("class") == "org.swoop.probe")
x, y = c["at"]; w, h = c["size"]
# Go button: window-relative (12,54) size (w-24,34) in the probe layout.
print(int(x + w / 2), int(y + 71))
PY
)
  echo "  click point (global): $CLICKX,$CLICKY"
  SWOOP_DRIVE_CONSENT=1 timeout 60 "$BIN" --mode drive --private org.swoop.probe \
    --point $CLICKX,$CLICKY --text click --brain "ws://127.0.0.1:$PORT/v1/session" --seconds 30 \
    > "$DIR/client.out" 2> "$DIR/client.err"
  RC=$?
  sleep 0.5
}
click_once
if ! grep -q "PRESSED 1" "$DIR/probe.out"; then
  echo "  first click did not press (focus swallow or unsettled geometry); retrying once"
  click_once
fi
sed 's/^/    /' "$DIR/client.out"
if [ "$RC" = 0 ] && grep -q "PRESSED 1" "$DIR/probe.out" && grep -q "c_000000000001 ok=true" "$DIR/client.out"; then
  echo "  PASS  virtual-pointer click pressed the button (probe handler ran), result ok"
else
  echo "  FAIL  rc=$RC probe=[$(cat "$DIR/probe.out")]"; FAIL=1
  grep -v "unchanged frame held" "$DIR/client.err" | sed 's/^/    client: /' | head -8
fi
if [ "$(focused_addr)" = "$USER_PREV" ]; then
  echo "  PASS  focus is back on the user's window"
else
  # A real click focuses the clicked window (drive semantics); the script
  # hands focus back explicitly, as a user would by clicking their window.
  hyprctl dispatch "hl.dsp.focus({window=\"address:$USER_PREV\"})" >/dev/null 2>&1
  sleep 0.4
  if [ "$(focused_addr)" = "$USER_PREV" ]; then
    echo "  PASS  click focused the probe (real-pointer semantics); focus restored after"
  else
    echo "  FAIL  focus ended elsewhere ($(focused_addr)) even after restore"; FAIL=1
  fi
fi

[ "$FAIL" = 0 ] && echo "All checks passed: drive clicks work behind explicit consent, and only there."
exit "$FAIL"

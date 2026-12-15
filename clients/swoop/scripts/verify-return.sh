#!/usr/bin/env bash
# Live proof that a plain `press return` works: the gate-floor trouble.
#
# The brain floors a plain Return (or Space, or spaced plain text) when it
# does not know the focused element: it asks for confirmation, a headless
# client denies by design, and the task stops. The client can now name the
# focus — `client.state` carries `ax_focus` (Swift parity) when the toolkit
# reports a focused element. This script proves the whole chain against the
# repo brain:
#
#   turn 1: `type "Swoop1"` (plain text, no element line), then a wait long
#           enough for the client's focus report to be fresh (the brain
#           ignores reports under 1.2 s old or read before the last
#           focus-moving line).
#   turn 2: `press return` — allowed because the report names the field;
#           the form submits and the page title becomes the evidence.
#
# The two turns matter: within one streamed batch the brain's planned-focus
# staleness rule floors Return by design (a real model replans each turn).
#
# Chromium is the proof target because its accessibility tree reports the
# focused element while its window is unfocused (measured). GTK4 does not
# (no FOCUSED state while unfocused) and foot exposes no AT-SPI tree at all,
# so plain Return still floors there — see FORK.md. Chromium needs
# --force-renderer-accessibility to build its tree at all.
#
# Safety: our own Chromium (scratch profile, own process group), focus given
# back before anything is sent and the run aborts if it ever holds focus,
# teardown by process group — never the user's browser (the script SKIPs if
# a Chromium window already exists, because the target would be ambiguous).
#
#   SWOOP_BIN     swoop binary           (default clients/target/debug/swoop)
#   SWOOP_PYTHON  Python with the brain  (default: python3 when it can import websockets)
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
BIN=${SWOOP_BIN:-$ROOT/clients/target/debug/swoop}
DIR=$(mktemp -d)
PIDS=()
PGID=""
FAIL=0

for cmd in hyprctl python3; do
  command -v "$cmd" >/dev/null || { echo "ABORT: $cmd is not on PATH (Omarchy ships it)"; exit 2; }
done
[ -x "$BIN" ] || { echo "ABORT: no swoop binary at $BIN (cargo build -p swoop)"; exit 2; }
command -v chromium >/dev/null || { echo "SKIP  no chromium on PATH; nothing was run"; rm -rf "$DIR"; exit 0; }

PY=${SWOOP_PYTHON:-}
if [ -z "$PY" ]; then
  if python3 -c "import websockets" 2>/dev/null; then PY=python3; fi
fi
if [ -z "$PY" ]; then
  echo "SKIP  no Python with websockets (set SWOOP_PYTHON to the brain's venv); nothing was run"
  rm -rf "$DIR"
  exit 0
fi

# A Chromium the user already has would make --private chromium ambiguous.
if hyprctl -j clients 2>/dev/null | grep -q '"class": "chromium"'; then
  echo "SKIP  a Chromium window already exists (yours?); the target would be ambiguous"
  rm -rf "$DIR"
  exit 0
fi

focused() { hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("class",""))'; }
ctitle() { hyprctl -j clients 2>/dev/null | python3 -c 'import json,sys; print(next((c.get("title","") for c in json.load(sys.stdin) if c.get("class")=="chromium"),""))'; }
cleanup() {
  exec 3>&- 2>/dev/null
  for p in "${PIDS[@]:-}"; do kill -TERM "$p" 2>/dev/null; done
  if [ -n "$PGID" ]; then kill -TERM -- "-$PGID" 2>/dev/null; fi
  sleep 0.3
  for p in "${PIDS[@]:-}"; do kill -KILL "$p" 2>/dev/null; done
  if [ -n "$PGID" ]; then kill -KILL -- "-$PGID" 2>/dev/null; fi
  pkill -KILL -f "user-data-dir=$DIR/profile" 2>/dev/null
  rm -rf "$DIR"
}
trap cleanup EXIT

PREV=$(hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("address",""))')
[ -n "$PREV" ] || { echo "ABORT: nothing has focus; not acting blind"; exit 2; }

cat > "$DIR/form.html" <<'HTML'
<!doctype html><title>probe</title>
<form id="f"><input id="i" autofocus oninput="document.title='TYPED:'+this.value"></form>
<script>document.getElementById('f').onsubmit=function(e){e.preventDefault();document.title='SUBMITTED:'+document.getElementById('i').value}</script>
HTML

setsid chromium --user-data-dir="$DIR/profile" --no-first-run --no-default-browser-check \
  --force-renderer-accessibility "file://$DIR/form.html" >/dev/null 2>&1 &
PGID=$!

# Wait for the page itself (title set), not just the window: the field must
# exist and be autofocused before anything types.
for _ in $(seq 1 150); do
  [ "$(ctitle)" = "probe - Chromium" ] && break
  sleep 0.1
done
if [ "$(ctitle)" != "probe - Chromium" ]; then
  echo "ABORT: scratch Chromium did not load the probe page (title: $(ctitle))"
  exit 2
fi
sleep 1
hyprctl dispatch "hl.dsp.focus({window=\"address:$PREV\"})" >/dev/null 2>&1
sleep 0.5
if [ "$(focused)" = "chromium" ]; then
  echo "ABORT: scratch Chromium has focus; acting would prove nothing"; exit 2
fi

printf 'type "Swoop1"\nwait 3000\n---\npress return\nwait 60000\ndone "submitted"\n' > "$DIR/script.txt"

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

echo "== a plain press return submits a form in a window that never has focus"
echo "brain on :$PORT, target chromium (focus stays on $(focused))"
"$BIN" --brain "ws://127.0.0.1:$PORT/v1/session" --mode background \
  --private chromium --text "type into the field and press return" --seconds 30 \
  > "$DIR/client.out" 2> "$DIR/client.err" &
CLIENT=$!
PIDS+=("$CLIENT")

for _ in $(seq 1 300); do
  case "$(ctitle)" in *"SUBMITTED:Swoop1"*) break;; esac
  sleep 0.1
done
if case "$(ctitle)" in *"SUBMITTED:Swoop1"*) true;; *) false;; esac; then
  echo "  PASS  the form submitted: title is now [$(ctitle)]"
else
  echo "  FAIL  title is [$(ctitle)] (want SUBMITTED:Swoop1: plain type + plain return)"; FAIL=1
  sed 's/^/    client: /' "$DIR/client.out" "$DIR/client.err"
fi
if grep -q "ok=false" "$DIR/client.out"; then
  echo "  FAIL  a command was refused: $(grep ok=false "$DIR/client.out")"; FAIL=1
fi
if [ "$(focused)" = "chromium" ]; then
  echo "  FAIL  the target took focus"; FAIL=1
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
elif grep -q "stopped: Esc pressed twice" "$DIR/client.out"; then
  wait "$CLIENT"; RC=$?
  echo "  PASS  swoop stop ended the session in ${LAT_MS} ms (rc=$RC)"
else
  echo "  FAIL  session ended without a stop (see client output above)"; FAIL=1
fi

[ "$FAIL" = 0 ] && echo "All checks passed: plain type + plain press return work when the client reports focus."
exit "$FAIL"

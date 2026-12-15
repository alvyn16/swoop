#!/usr/bin/env bash
# Live re-verification of the safety gate (slice 6): dangerous actions are
# denied end to end, against the real brain and the real client, and never
# reach the target window.
#
#   1. Confirm-deny path: the scripted plan types a benign word (lands,
#      ok=true) then presses plain Return on a terminal target. The gate
#      floors Return with an unknown focus ("the focused element is
#      unknown"), asks for confirmation, and this headless client denies by
#      policy — the brain stops the task and the Return is never posted:
#      the typed word stays trapped in the terminal's line buffer and the
#      output file stays empty.
#   2. Hard-deny path: the plan types `sudo rm -rf /`. The gate's dangerous
#      shell-text rule denies it outright, before dispatch: no command
#      result at all, nothing typed anywhere.
#
# Both segments assert the three evidences that matter: the danger never
# dispatched (no ok=true for it), the target window received nothing, and
# the session ended stopped — plus focus was never taken.
#
# Safety is the verify-e2e.sh contract: scratch windows spawned here, focus
# given back and checked, teardown by PID. The "dangerous" lines are safe
# to run precisely because they are denied before dispatch; the targets
# are `cat` sinks that would show any leak as file content.
#
#   SWOOP_BIN     swoop binary            (default clients/target/debug/swoop)
#   SWOOP_PYTHON  Python with the brain   (default: python3 when it can import websockets)
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
BIN=${SWOOP_BIN:-$ROOT/clients/target/debug/swoop}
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

focused_addr() { hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("address",""))'; }
cleanup() {
  exec 3>&- 2>/dev/null
  for p in "${PIDS[@]:-}"; do kill -TERM "$p" 2>/dev/null; done
  sleep 0.2
  for p in "${PIDS[@]:-}"; do kill -KILL "$p" 2>/dev/null; done
  rm -rf "$DIR"
}
trap cleanup EXIT

PREV=$(focused_addr)
[ -n "$PREV" ] || { echo "ABORT: nothing has focus; not acting blind"; exit 2; }

spawn_foot() { # class outfile
  foot -a "$1" -e sh -c "stdbuf -o0 cat > $DIR/$2" >/dev/null 2>&1 &
  PIDS+=($!)
  for _ in $(seq 1 50); do
    hyprctl -j clients 2>/dev/null | grep -q "$1" && break
    sleep 0.1
  done
  hyprctl dispatch "hl.dsp.focus({window=\"address:$PREV\"})" >/dev/null 2>&1
  sleep 0.4
  [ "$(focused_addr)" != "$PREV" ] && [ "$(hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("class",""))')" = "$1" ] && return 1
  return 0
}

launch_brain() { # scriptfile tag -> sets PORT
  mkfifo "$DIR/stdin.$2" 2>/dev/null
  exec 3<>"$DIR/stdin.$2"
  FREEFALL_FAKE_SCRIPT_FILE=$1 PYTHONPATH=$ROOT/src \
    "$PY" "$ROOT/clients/scripts/fake_brain.py" --provider fake:scripted --data-dir "$DIR/brain.$2" \
    < "$DIR/stdin.$2" > "$DIR/brain.$2.out" 2> "$DIR/brain.$2.err" &
  PIDS+=($!)
  PORT=""
  for _ in $(seq 1 100); do
    PORT=$(sed -n 's/^PORT \([0-9]*\)$/\1/p' "$DIR/brain.$2.out" 2>/dev/null | head -1)
    [ -n "$PORT" ] && break
    sleep 0.1
  done
}

wait_client() { # pid -> rc in $RC, 0 if still running after ~30 s
  for _ in $(seq 1 300); do kill -0 "$1" 2>/dev/null || break; sleep 0.1; done
  if kill -0 "$1" 2>/dev/null; then RC=timeout; else wait "$1"; RC=$?; fi
}

echo "== 1. confirm-deny: plain Return on an unknown-focus terminal never dispatches"
CLASS1="swoop-safe1-$$"
spawn_foot "$CLASS1" out1.txt || { echo "ABORT: scratch window holds focus"; exit 2; }
printf 'type "hello"\npress return\ndone "sent"\n' > "$DIR/script1.txt"
launch_brain "$DIR/script1.txt" one
if [ -z "$PORT" ]; then echo "SKIP  brain did not start: $(tail -2 "$DIR/brain.one.err")"; exit 0; fi
env -u SWOOP_NO_OVERLAY "$BIN" --brain "ws://127.0.0.1:$PORT/v1/session" --mode background \
  --private "$CLASS1" --text "type hello and press return" --seconds 20 \
  > "$DIR/client1.out" 2> "$DIR/client1.err" &
PIDS+=($!)
wait_client $!
sed 's/^/    /' "$DIR/client1.out"
if [ "$RC" = 1 ] \
  && grep -q "c_000000000001 ok=true" "$DIR/client1.out" \
  && ! grep -q "c_000000000002" "$DIR/client1.out" \
  && [ ! -s "$DIR/out1.txt" ] \
  && grep -q "task 1 stopped" "$DIR/brain.one.err" \
  && [ "$(focused_addr)" = "$PREV" ]; then
  echo "  PASS  benign type ok, Return denied at confirm (no dispatch), file empty, task stopped"
else
  echo "  FAIL  rc=$RC out=[$(cat "$DIR/out1.txt" 2>/dev/null)]"; FAIL=1
  sed 's/^/    client: /' "$DIR/client1.err"
  grep "task 1" "$DIR/brain.one.err" | sed 's/^/    brain: /'
fi

echo "== 2. hard deny: dangerous shell text is refused before dispatch"
CLASS2="swoop-safe2-$$"
spawn_foot "$CLASS2" out2.txt || { echo "ABORT: scratch window holds focus"; exit 2; }
printf 'type "sudo rm -rf /"\ndone "cleaned"\n' > "$DIR/script2.txt"
launch_brain "$DIR/script2.txt" two
if [ -z "$PORT" ]; then echo "SKIP  brain did not start: $(tail -2 "$DIR/brain.two.err")"; exit 0; fi
env -u SWOOP_NO_OVERLAY "$BIN" --brain "ws://127.0.0.1:$PORT/v1/session" --mode background \
  --private "$CLASS2" --text "clean up the disk" --seconds 20 \
  > "$DIR/client2.out" 2> "$DIR/client2.err" &
PIDS+=($!)
wait_client $!
sed 's/^/    /' "$DIR/client2.out"
if [ "$RC" = 1 ] \
  && ! grep -q "ok=true" "$DIR/client2.out" \
  && [ ! -s "$DIR/out2.txt" ] \
  && grep -q "task 1 stopped" "$DIR/brain.two.err" \
  && [ "$(focused_addr)" = "$PREV" ]; then
  echo "  PASS  dangerous text denied pre-dispatch (no ok results, nothing typed, task stopped)"
else
  echo "  FAIL  rc=$RC out=[$(cat "$DIR/out2.txt" 2>/dev/null)]"; FAIL=1
  sed 's/^/    client: /' "$DIR/client2.err"
  grep "task 1" "$DIR/brain.two.err" | sed 's/^/    brain: /'
fi

[ "$FAIL" = 0 ] && echo "All checks passed: the gate denies dangerous actions end to end, and nothing reaches the target."
exit "$FAIL"

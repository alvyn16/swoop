#!/usr/bin/env bash
# Live check of push-to-talk press/release (slice 5):
#
#   voice-start  spawns the recorder detached and records its pid in the
#                runtime dir (a second press is a no-op, same pid).
#   voice-stop   signals the recorder, parses its WAV, sends the utterance;
#                the brain transcribes it (whisper-local) and the transcript
#                becomes the task.
#
# Segment 1 substitutes a fake `pw-record` (via PATH) that honours the real
# one's contract — write the WAV to the target path, exit on SIGTERM — with
# the JFK sample as its "recording". That proves swoop's start/stop/state/
# send mechanics deterministically; the real recorder's capture is proven
# in segment 2 and in verify-voice.sh. (Feeding speech through a virtual
# PipeWire monitor instead was tried and abandoned: the chain clips badly
# on this setup — gain staging, not swoop code; see FORK.md.)
#
#   2. Live press/release with the real pw-record on the default source:
#      1.5 s of room silence → brain gate "No speech heard", exit 1.
#   3. Stray release: voice-stop with nothing recording exits 1 and says so.
#
# The whisper-server/model are cached under
# ${XDG_CACHE_HOME:-~/.cache}/swoop-voice as in verify-voice.sh.
#
#   SWOOP_BIN     swoop binary            (default clients/target/debug/swoop)
#   SWOOP_PYTHON  Python with the brain   (default: python3 when it can import websockets)
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
BIN=${SWOOP_BIN:-$ROOT/clients/target/debug/swoop}
CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/swoop-voice"
SERVER_BIN=$CACHE/whisper.cpp/build/bin/whisper-server
MODEL=$CACHE/ggml-tiny.en.bin
[ -f "$CACHE/ggml-base.en.bin" ] && MODEL=$CACHE/ggml-base.en.bin
JFK=$CACHE/jfk.wav
RT="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
DIR=$(mktemp -d)
PIDS=()
SRV=""
FAIL=0

for cmd in python3 curl; do
  command -v "$cmd" >/dev/null || { echo "ABORT: $cmd is not on PATH"; exit 2; }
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

# A recording left over from an interrupted earlier run would confuse the
# state assertions; refuse to clobber someone else's in-flight dictation.
if [ -f "$RT/swoop-voice.pid" ]; then
  echo "ABORT: $RT/swoop-voice.pid exists (a recording is already in flight?)"
  exit 2
fi

cleanup() {
  exec 3>&- 2>/dev/null
  for p in "${PIDS[@]:-}"; do kill -TERM "$p" 2>/dev/null; done
  [ -n "$SRV" ] && kill -TERM -- "-$SRV" 2>/dev/null
  sleep 0.3
  for p in "${PIDS[@]:-}"; do kill -KILL "$p" 2>/dev/null; done
  [ -n "$SRV" ] && kill -KILL -- "-$SRV" 2>/dev/null
  # Our recorder child, if a failure path stranded it: pidfile is the record.
  if [ -f "$RT/swoop-voice.pid" ]; then
    kill -TERM "$(cat "$RT/swoop-voice.pid")" 2>/dev/null
    rm -f "$RT/swoop-voice.pid" "$RT/swoop-voice.wav"
  fi
  rm -rf "$DIR"
}
trap cleanup EXIT

# --- prerequisites (same cache as verify-voice.sh) --------------------------
mkdir -p "$CACHE"
if [ ! -x "$SERVER_BIN" ] || [ ! -f "$MODEL" ] || [ ! -f "$JFK" ]; then
  echo "SKIP  whisper cache cold ($CACHE); run scripts/verify-voice.sh once to build/download it"
  rm -rf "$DIR"
  exit 0
fi
if curl -fsS --max-time 2 http://127.0.0.1:8178/ >/dev/null 2>&1; then
  echo "SKIP  something is already listening on 8178 (a whisper-server you own?)"
  rm -rf "$DIR"
  exit 0
fi

setsid "$SERVER_BIN" --host 127.0.0.1 --port 8178 --inference-path /v1/audio/transcriptions \
  -l en -m "$MODEL" > "$DIR/server.log" 2>&1 &
SRV=$!
for _ in $(seq 1 50); do curl -fsS --max-time 2 http://127.0.0.1:8178/ >/dev/null 2>&1 && break; sleep 0.2; done
if ! curl -fsS --max-time 2 http://127.0.0.1:8178/ >/dev/null 2>&1; then
  echo "SKIP  whisper-server did not come up: $(tail -2 "$DIR/server.log")"
  rm -rf "$DIR"
  exit 0
fi

printf 'say "heard you"\ndone "dictated task planned"\n' > "$DIR/script.txt"
mkfifo "$DIR/stdin"
exec 3<>"$DIR/stdin"
FREEFALL_FAKE_SCRIPT_FILE=$DIR/script.txt PYTHONPATH=$ROOT/src \
  "$PY" "$ROOT/clients/scripts/fake_brain.py" --provider fake:scripted --stt whisper-local --data-dir "$DIR/brain" \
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
BRAIN="ws://127.0.0.1:$PORT/v1/session"

echo "== 1. press/release with a stand-in recorder: phrase becomes a task"
mkdir -p "$DIR/bin"
cat > "$DIR/bin/pw-record" <<EOF
#!/bin/sh
# Stand-in honoring pw-record's contract: target WAV is the last argument;
# "recording" is holding still until SIGTERM.
trap 'exit 0' TERM INT
for last; do :; done
cp "$JFK" "\$last"
while :; do sleep 0.2; done
EOF
chmod +x "$DIR/bin/pw-record"

PATH="$DIR/bin:$PATH" "$BIN" voice-start > "$DIR/start1.out" 2> "$DIR/start1.err"
SRC1=$?
PID1=$(cat "$RT/swoop-voice.pid" 2>/dev/null)
PATH="$DIR/bin:$PATH" "$BIN" voice-start > "$DIR/start2.out" 2> "$DIR/start2.err"
SRC2=$?
PID2=$(cat "$RT/swoop-voice.pid" 2>/dev/null)
if [ "$SRC1" = 0 ] && [ "$SRC2" = 0 ] && [ -n "$PID1" ] && [ "$PID1" = "$PID2" ] && [ -d "/proc/$PID1" ]; then
  echo "  PASS  double press is a no-op (same recorder pid $PID1, alive)"
else
  echo "  FAIL  start rc=$SRC1/$SRC2 pid1=$PID1 pid2=$PID2"; FAIL=1
  sed 's/^/    /' "$DIR/start1.err" "$DIR/start2.err"
fi

timeout 60 "$BIN" voice-stop --brain "$BRAIN" > "$DIR/stop.out" 2> "$DIR/stop.err"
RC=$?
sed 's/^/    /' "$DIR/stop.out"
if [ "$RC" = 0 ] && grep -qi "ask not what your country" "$DIR/stop.out" && grep -q "task done:" "$DIR/stop.out" \
  && [ ! -f "$RT/swoop-voice.pid" ] && [ ! -f "$RT/swoop-voice.wav" ]; then
  echo "  PASS  release sent the phrase (transcript task), state cleaned up"
else
  echo "  FAIL  rc=$RC (want 0 + transcript title + state gone)"; FAIL=1
  sed 's/^/    client: /' "$DIR/stop.err"
fi

echo "== 2. live press/release with the real pw-record (room silence)"
if command -v pw-record >/dev/null; then
  "$BIN" voice-start > "$DIR/lstart.out" 2> "$DIR/lstart.err"; SRC=$?
  sleep 1.5
  timeout 60 "$BIN" voice-stop --brain "$BRAIN" > "$DIR/lstop.out" 2> "$DIR/lstop.err"; RC=$?
  if [ "$SRC" = 0 ] && [ "$RC" = 1 ] && grep -q "No speech heard" "$DIR/lstop.err" && [ ! -f "$RT/swoop-voice.pid" ]; then
    echo "  PASS  real recorder captured, brain gate answered, state cleaned"
  else
    echo "  FAIL  start_rc=$SRC stop_rc=$RC (want 0/1 + 'No speech heard')"; FAIL=1
    sed 's/^/    client: /' "$DIR/lstart.err" "$DIR/lstop.err" "$DIR/lstop.out"
  fi
else
  echo "  SKIP  no pw-record on this machine"
fi

echo "== 3. stray release (voice-stop with nothing recording)"
"$BIN" voice-stop --brain "$BRAIN" > "$DIR/stray.out" 2> "$DIR/stray.err"
RC=$?
if [ "$RC" = 1 ] && grep -q "not recording" "$DIR/stray.err"; then
  echo "  PASS  stray release refused cleanly before connecting"
else
  echo "  FAIL  rc=$RC err=[$(cat "$DIR/stray.err")]"; FAIL=1
fi

[ "$FAIL" = 0 ] && echo "All checks passed: press/release dictation works, and stray releases are harmless."
exit "$FAIL"

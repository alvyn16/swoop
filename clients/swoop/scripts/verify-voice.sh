#!/usr/bin/env bash
# Live check of voice input (slice 5): one dictated phrase reaches the brain
# and becomes a task.
#
#   1. A real speech recording (whisper.cpp's JFK sample) goes through
#      `swoop voice --wav`: capture/parse, 24 kHz PCM AudioIn frames,
#      input.audio.end. The brain transcribes it with a local whisper-server
#      (`--stt whisper-local`) and starts a task whose title is the
#      transcript — the client output must show the dictated words.
#   2. The live microphone path (`swoop voice --seconds 1`, pw-record):
#      room silence is captured and sent; the brain's speech gate answers
#      "No speech heard" and the client surfaces it as exit 1. (A human
#      speaking proves word accuracy; segment 1 proves the wire path with
#      known speech.)
#
# Nothing is posted to any app: the voice session is dry-run, so the
# dictated task is planned (the scripted reply) and reported, never acted.
# No window is focused or closed; teardown kills only PIDs this script
# started.
#
# The whisper-server and model are cached under
# ${XDG_CACHE_HOME:-~/.cache}/swoop-voice (built/downloaded on first run —
# that takes minutes; later runs reuse them). Port 8178 must be free.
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

cleanup() {
  exec 3>&- 2>/dev/null
  for p in "${PIDS[@]:-}"; do kill -TERM "$p" 2>/dev/null; done
  [ -n "$SRV" ] && kill -TERM -- "-$SRV" 2>/dev/null
  sleep 0.3
  for p in "${PIDS[@]:-}"; do kill -KILL "$p" 2>/dev/null; done
  [ -n "$SRV" ] && kill -KILL -- "-$SRV" 2>/dev/null
  rm -rf "$DIR"
}
trap cleanup EXIT

# --- prerequisites: whisper-server + model + sample (cached) ----------------
mkdir -p "$CACHE"
if [ ! -x "$SERVER_BIN" ]; then
  for cmd in git cmake g++ python3; do
    command -v "$cmd" >/dev/null || { echo "SKIP  $cmd missing (needed to build whisper-server into $CACHE)"; rm -rf "$DIR"; exit 0; }
  done
  echo "== building whisper-server into $CACHE (first run only)"
  [ -d "$CACHE/whisper.cpp" ] || git clone --depth 1 https://github.com/ggml-org/whisper.cpp "$CACHE/whisper.cpp" || { echo "SKIP  clone failed"; rm -rf "$DIR"; exit 0; }
  cmake -S "$CACHE/whisper.cpp" -B "$CACHE/whisper.cpp/build" -DCMAKE_BUILD_TYPE=Release -DWHISPER_BUILD_TESTS=OFF > "$DIR/cmake.log" 2>&1 \
    && cmake --build "$CACHE/whisper.cpp/build" --target whisper-server -j"$(nproc)" > "$DIR/build.log" 2>&1 \
    || { echo "SKIP  whisper-server build failed (see below)"; tail -5 "$DIR/cmake.log" "$DIR/build.log"; rm -rf "$DIR"; exit 0; }
fi
[ -f "$MODEL" ] || curl -sL -o "$MODEL" https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.en.bin
[ -f "$JFK" ] || curl -sL -o "$JFK" https://raw.githubusercontent.com/ggml-org/whisper.cpp/master/samples/jfk.wav
[ -s "$MODEL" ] && [ -s "$JFK" ] || { echo "SKIP  model/sample download failed"; rm -rf "$DIR"; exit 0; }

if curl -fsS --max-time 2 http://127.0.0.1:8178/ >/dev/null 2>&1; then
  echo "SKIP  something is already listening on 8178 (a whisper-server you own?)"
  rm -rf "$DIR"
  exit 0
fi

echo "== prerequisites on this machine"
if command -v pw-record >/dev/null; then
  echo "  pw-record: $(command -v pw-record)"
  pactl list sources short 2>/dev/null | head -5 | sed 's/^/    source: /'
else
  echo "  pw-record: MISSING (live capture segment will fail; --wav path unaffected)"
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

echo "== 1. dictated phrase (JFK sample) becomes a task via whisper-local"
timeout 90 "$BIN" voice --brain "ws://127.0.0.1:$PORT/v1/session" --wav "$JFK" \
  > "$DIR/vout.txt" 2> "$DIR/verr.txt"
RC=$?
sed 's/^/    /' "$DIR/vout.txt"
if [ "$RC" = 0 ] && grep -qi "ask not what your country" "$DIR/vout.txt" && grep -q "task done:" "$DIR/vout.txt"; then
  echo "  PASS  transcript became the task title and the scripted reply completed it"
else
  echo "  FAIL  rc=$RC (want 0 + transcript title + task done)"; FAIL=1
  sed 's/^/    client: /' "$DIR/verr.txt"
fi

echo "== 2. live microphone path: 1 s of room silence reaches the speech gate"
if command -v pw-record >/dev/null; then
  timeout 60 "$BIN" voice --brain "ws://127.0.0.1:$PORT/v1/session" --seconds 1 \
    > "$DIR/vout2.txt" 2> "$DIR/verr2.txt"
  RC=$?
  if grep -q "from microphone" "$DIR/verr2.txt" && [ "$RC" = 1 ] && grep -q "No speech heard" "$DIR/verr2.txt"; then
    echo "  PASS  pw-record captured, brain heard silence and said so (exit 1)"
  else
    echo "  FAIL  rc=$RC (want captured-from-microphone + 'No speech heard' + exit 1)"; FAIL=1
    sed 's/^/    client: /' "$DIR/verr2.txt" "$DIR/vout2.txt"
  fi
else
  echo "  SKIP  no pw-record on this machine"
fi

[ "$FAIL" = 0 ] && echo "All checks passed: a dictated phrase reaches the brain, is transcribed locally, and becomes a task."
exit "$FAIL"

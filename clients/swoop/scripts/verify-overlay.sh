#!/usr/bin/env bash
# Live check of the overlay companion (slice 4): a layer-shell surface that
# is visible, takes no focus, and stops cleanly.
#
#   1. `swoop overlay --color ff00ff` appears in `hyprctl -j layers` on the
#      top layer, and a grim screenshot shows exactly that colour where
#      Hyprland places it (bottom-right, 160x28 logical points).
#   2. Focus never moves: the active window before and after is the same.
#   3. SIGTERM stops it: exit 0 within moments, surface destroyed, layer
#      gone from Hyprland's list, focus still where it was.
#   4. The `--hold-ms` deadline stops it the same way on its own.
#
# Nothing is typed, focused or closed: the overlay is a layer surface, not a
# window, and it requests no keyboard. Teardown kills only the overlay PIDs
# this script started.
#
#   SWOOP_BIN  swoop binary (default clients/target/debug/swoop)
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
BIN=${SWOOP_BIN:-$ROOT/clients/target/debug/swoop}
NS=swoop-companion
DIR=$(mktemp -d)
PIDS=()
FAIL=0

for cmd in hyprctl grim python3; do
  command -v "$cmd" >/dev/null || { echo "ABORT: $cmd is not on PATH (Omarchy ships it)"; exit 2; }
done
[ -x "$BIN" ] || { echo "ABORT: no swoop binary at $BIN (cargo build -p swoop)"; exit 2; }

active_addr() { hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("address",""))'; }
# "x y w h level" of our layer, or empty.
layer_rect() {
  hyprctl -j layers 2>/dev/null | python3 -c '
import json, sys
for mon in json.load(sys.stdin).values():
    for lvl, surfaces in mon["levels"].items():
        for s in surfaces:
            if s.get("namespace") == "'"$NS"'":
                print(s["x"], s["y"], s["w"], s["h"], lvl)
'
}
cleanup() {
  for p in "${PIDS[@]:-}"; do kill -TERM "$p" 2>/dev/null; done
  sleep 0.3
  for p in "${PIDS[@]:-}"; do kill -KILL "$p" 2>/dev/null; done
  rm -rf "$DIR"
}
trap cleanup EXIT

PREV=$(active_addr)
[ -n "$PREV" ] || { echo "ABORT: nothing has focus; the focus check needs a window to compare against"; exit 2; }
if [ -n "$(layer_rect)" ]; then
  echo "ABORT: a $NS surface is already up (another swoop overlay running?)"; exit 2
fi

echo "== 1. the companion appears, in the colour asked for, without focus"
"$BIN" overlay --color ff00ff --hold-ms 30000 > "$DIR/out.txt" 2> "$DIR/err.txt" &
OVERLAY=$!
PIDS+=("$OVERLAY")
RECT=""
for _ in $(seq 1 50); do
  RECT=$(layer_rect)
  [ -n "$RECT" ] && break
  sleep 0.1
done
if [ -z "$RECT" ]; then
  echo "  FAIL  no $NS layer appeared; overlay said: $(cat "$DIR/err.txt")"; FAIL=1
else
  set -- $RECT
  LX=$1; LY=$2; LW=$3; LH=$4
  echo "  layer at $LX,$LY ${LW}x${LH} (level $5)"
  # Poll the centre pixel: the layer is listed by Hyprland the moment it is
  # created, before our first buffer lands, and it fades in — a single
  # sample can catch either the empty surface or a mid-fade blend.
  PX=""
  for _ in $(seq 1 50); do
    grim -s 1 -t ppm - > "$DIR/shot.ppm" 2>/dev/null
    PX=$(python3 - "$DIR/shot.ppm" "$LX" "$LY" "$LW" "$LH" <<'PY'
import sys
d = open(sys.argv[1], "rb").read()
parts = d.split(b"\n", 3)
w, h = map(int, parts[1].split())
px = parts[3]
cx = int(sys.argv[2]) + int(sys.argv[4]) // 2
cy = int(sys.argv[3]) + int(sys.argv[5]) // 2
i = (cy * w + cx) * 3
print(" ".join(str(b) for b in px[i:i + 3]))
PY
)
    set -- $PX
    if [ "${1:-0}" -ge 247 ] && [ "${2:-9}" -le 8 ] && [ "${3:-0}" -ge 247 ]; then
      break
    fi
    sleep 0.1
  done
  echo "  centre pixel: $PX (want 255 0 255)"
  if [ "${1:-0}" -ge 247 ] && [ "${2:-9}" -le 8 ] && [ "${3:-0}" -ge 247 ]; then
    echo "  PASS  the surface is visible in the asked-for colour"
  else
    echo "  FAIL  centre pixel is not magenta"; FAIL=1
  fi
fi
if [ "$(active_addr)" = "$PREV" ]; then
  echo "  PASS  focus never moved"
else
  echo "  FAIL  the active window changed while the overlay was up"; FAIL=1
fi

echo "== 2. SIGTERM stops it cleanly (exit 0, surface destroyed)"
kill -TERM "$OVERLAY" 2>/dev/null
for _ in $(seq 1 40); do kill -0 "$OVERLAY" 2>/dev/null || break; sleep 0.05; done
if kill -0 "$OVERLAY" 2>/dev/null; then
  echo "  FAIL  overlay still running 2 s after SIGTERM"; FAIL=1
else
  wait "$OVERLAY"; RC=$?
  GONE=""
  for _ in $(seq 1 20); do [ -z "$(layer_rect)" ] && GONE=1 && break; sleep 0.1; done
  if [ "$RC" = 0 ] && [ -n "$GONE" ] && [ "$(active_addr)" = "$PREV" ]; then
    echo "  PASS  exited 0, layer gone, focus untouched"
  else
    echo "  FAIL  rc=$RC layer_gone=${GONE:-no} focus_changed=$([ "$(active_addr)" = "$PREV" ] && echo no || echo yes)"; FAIL=1
  fi
fi

echo "== 3. the hold deadline stops it on its own"
"$BIN" overlay --color 00ff00 --hold-ms 1500 > "$DIR/out2.txt" 2> "$DIR/err2.txt" &
OVERLAY2=$!
PIDS+=("$OVERLAY2")
RECT=""
for _ in $(seq 1 50); do
  RECT=$(layer_rect)
  [ -n "$RECT" ] && break
  sleep 0.1
done
[ -n "$RECT" ] && echo "  appeared again" || { echo "  FAIL  second launch never appeared: $(cat "$DIR/err2.txt")"; FAIL=1; }
wait "$OVERLAY2"; RC=$?
sleep 0.3
if [ "$RC" = 0 ] && [ -z "$(layer_rect)" ]; then
  echo "  PASS  expired on its own: exit 0, layer gone"
else
  echo "  FAIL  rc=$RC layer_after=$(layer_rect)"; FAIL=1
fi

[ "$FAIL" = 0 ] && echo "All checks passed: the companion is visible, takes no focus, and stops cleanly."
exit "$FAIL"

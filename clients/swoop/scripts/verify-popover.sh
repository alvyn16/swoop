#!/usr/bin/env bash
# Live check of the popover (slice 4): a keyboard-interactive layer surface
# for mode switching that is visible when summoned, theme-aware, and gives
# focus back when dismissed.
#
#   1. Summoned, it appears on the top layer (swoop-popover namespace) in the
#      current theme's colours: background at the corner, the selected-mode
#      segment in accent.
#   2. It really holds the keyboard while summoned: a window-less
#      `send_shortcut` (keys go to the focused surface) pressing `2` moves
#      the selection to background, proven by its log line AND by the
#      segment colours swapping in a grim screenshot.
#   3. Escape dismisses it: exit 0, layer gone, and the window that had
#      focus before summoning has it again (net focus unchanged).
#   4. A second summon: `3` then Return confirms guide mode on stdout,
#      same clean dismissal and focus restore.
#
# The popover taking the keyboard while up is its purpose (it was summoned
# explicitly); the contract checked here is that dismissal restores focus.
# Nothing is typed into any window: injected keys go to the focused layer
# surface only. Teardown kills only the popover PIDs this script started;
# no window is closed or focused by the script itself.
#
#   SWOOP_BIN  swoop binary (default clients/target/debug/swoop)
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
BIN=${SWOOP_BIN:-$ROOT/clients/target/debug/swoop}
NS=swoop-popover
DIR=$(mktemp -d)
PIDS=()
FAIL=0

for cmd in hyprctl grim python3; do
  command -v "$cmd" >/dev/null || { echo "ABORT: $cmd is not on PATH (Omarchy ships it)"; exit 2; }
done
[ -x "$BIN" ] || { echo "ABORT: no swoop binary at $BIN (cargo build -p swoop)"; exit 2; }

active_addr() { hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("address",""))'; }
layer_rect() {
  hyprctl -j layers 2>/dev/null | python3 -c '
import json, sys
for mon in json.load(sys.stdin).values():
    for surfaces in mon["levels"].values():
        for s in surfaces:
            if s.get("namespace") == "'"$NS"'":
                print(s["x"], s["y"], s["w"], s["h"])
'
}
# "r g b" of a grim -s 1 screenshot at logical point $2,$3 of file $1.
pixel() {
  python3 - "$1" "$2" "$3" <<'PY'
import sys
d = open(sys.argv[1], "rb").read()
parts = d.split(b"\n", 3)
w, h = map(int, parts[1].split())
px = parts[3]
i = (int(sys.argv[3]) * w + int(sys.argv[2])) * 3
print(" ".join(str(b) for b in px[i:i + 3]))
PY
}
# Poll until pixel at ($2,$3) equals ($4,$5,$6) within +-8, else fail.
want_pixel() { # x y r g b
  local px=$1 py=$2 er=$3 eg=$4 eb=$5 pr pg pb
  for _ in $(seq 1 40); do
    grim -s 1 -t ppm - > "$DIR/shot.ppm" 2>/dev/null
    read -r pr pg pb <<< "$(pixel "$DIR/shot.ppm" "$px" "$py")"
    if [ "${pr:-0}" -ge $((er - 8)) ] && [ "${pr:-99}" -le $((er + 8)) ] \
      && [ "${pg:-99}" -ge $((eg - 8)) ] && [ "${pg:-99}" -le $((eg + 8)) ] \
      && [ "${pb:-99}" -ge $((eb - 8)) ] && [ "${pb:-99}" -le $((eb + 8)) ]; then
      return 0
    fi
    sleep 0.1
  done
  return 1
}
key() { hyprctl dispatch "hl.dsp.send_shortcut({mods=\"\", key=\"$1\"})" >/dev/null 2>&1; }
cleanup() {
  for p in "${PIDS[@]:-}"; do kill -TERM "$p" 2>/dev/null; done
  sleep 0.3
  for p in "${PIDS[@]:-}"; do kill -KILL "$p" 2>/dev/null; done
  rm -rf "$DIR"
}
trap cleanup EXIT

PREV=$(active_addr)
[ -n "$PREV" ] || { echo "ABORT: nothing has focus; the restore check needs a window to compare against"; exit 2; }
if [ -n "$(layer_rect)" ]; then
  echo "ABORT: a $NS surface is already up (another swoop popover running?)"; exit 2
fi

# Expected theme colours (the popover renders accent/background/muted from
# the current Omarchy theme). Missing file: pixel asserts are skipped.
ACCENT=""; BG=""
for f in "${XDG_STATE_HOME:-$HOME/.local/state}/omarchy/current/theme/colors.toml" "$HOME/.config/omarchy/current/theme/colors.toml"; do
  [ -f "$f" ] || continue
  eval "$(python3 - "$f" <<'PY'
import re, sys
text = open(sys.argv[1]).read()
def col(key):
    m = re.search(rf'^{key}\s*=\s*"#([0-9a-fA-F]{{6}})"', text, re.M)
    return m.group(1) if m else ""
def rgb(h):
    return " ".join(str(int(h[i:i + 2], 16)) for i in (0, 2, 4)) if h else ""
print(f'ACCENT="{rgb(col("accent"))}"')
print(f'BG="{rgb(col("background"))}"')
PY
)"
  [ -n "$ACCENT" ] && break
done

echo "== 1. summoned: visible in theme colours, keys move the selection, Esc dismisses + restores"
"$BIN" popover --hold-ms 30000 > "$DIR/out1.txt" 2> "$DIR/err1.txt" &
POP1=$!
PIDS+=("$POP1")
RECT=""
for _ in $(seq 1 50); do
  RECT=$(layer_rect)
  [ -n "$RECT" ] && break
  sleep 0.1
done
if [ -z "$RECT" ]; then
  echo "  FAIL  no $NS layer appeared; popover said: $(cat "$DIR/err1.txt")"; FAIL=1
else
  set -- $RECT
  LX=$1; LY=$2
  echo "  layer at $LX,$LY ${3}x${4}"
  if [ -n "$ACCENT" ]; then
    set -- $BG
    want_pixel $((LX + 2)) $((LY + 2)) "$1" "$2" "$3" \
      && echo "  PASS  corner pixel is the theme background" \
      || { echo "  FAIL  corner pixel is not the theme background"; FAIL=1; }
    # Segment centres (SEG geometry in overlay.rs): seg0 (52,66), seg1 (148,66).
    set -- $ACCENT
    want_pixel $((LX + 52)) $((LY + 66)) "$1" "$2" "$3" \
      && echo "  PASS  segment 1 (dry-run) starts selected, in accent" \
      || { echo "  FAIL  segment 1 is not accent at summon"; FAIL=1; }
  else
    echo "  SKIP  pixel asserts (no theme colours.toml found)"
  fi
  key 2
  sleep 0.5
  if grep -q "popover: mode=background" "$DIR/err1.txt"; then
    echo "  PASS  key 2 reached the popover (mode=background logged)"
  else
    echo "  FAIL  key 2 did not reach the popover: $(cat "$DIR/err1.txt")"; FAIL=1
  fi
  if [ -n "$ACCENT" ]; then
    set -- $ACCENT
    want_pixel $((LX + 148)) $((LY + 66)) "$1" "$2" "$3" \
      && echo "  PASS  segment 2 is now accent (screenshot agrees)" \
      || { echo "  FAIL  segment 2 did not become accent"; FAIL=1; }
  fi
  if [ "$(active_addr)" = "$PREV" ]; then
    echo "  PASS  the user's window still reports focus while summoned"
  else
    echo "  FAIL  active window changed while summoned"; FAIL=1
  fi
  key Escape
  for _ in $(seq 1 40); do kill -0 "$POP1" 2>/dev/null || break; sleep 0.1; done
  if kill -0 "$POP1" 2>/dev/null; then
    echo "  FAIL  Escape did not dismiss the popover"; FAIL=1
    kill -TERM "$POP1" 2>/dev/null
  else
    wait "$POP1"; RC=$?
    GONE=""
    for _ in $(seq 1 20); do [ -z "$(layer_rect)" ] && GONE=1 && break; sleep 0.1; done
    if [ "$RC" = 0 ] && [ -n "$GONE" ] && [ "$(active_addr)" = "$PREV" ] && [ ! -s "$DIR/out1.txt" ]; then
      echo "  PASS  Escape: exit 0, layer gone, focus restored, nothing confirmed"
    else
      echo "  FAIL  rc=$RC gone=${GONE:-no} focus_now=$(active_addr) stdout=[$(cat "$DIR/out1.txt")]"; FAIL=1
    fi
  fi
fi

echo "== 2. summoned again: 3 + Return confirms guide, same clean dismissal"
"$BIN" popover --hold-ms 30000 > "$DIR/out2.txt" 2> "$DIR/err2.txt" &
POP2=$!
PIDS+=("$POP2")
for _ in $(seq 1 50); do [ -n "$(layer_rect)" ] && break; sleep 0.1; done
sleep 0.5
key 3
sleep 0.4
key Return
for _ in $(seq 1 40); do kill -0 "$POP2" 2>/dev/null || break; sleep 0.1; done
if kill -0 "$POP2" 2>/dev/null; then
  echo "  FAIL  Return did not dismiss the popover"; FAIL=1
  kill -TERM "$POP2" 2>/dev/null
else
  wait "$POP2"; RC=$?
  if [ "$RC" = 0 ] && grep -qx "popover: selected guide" "$DIR/out2.txt" \
    && [ -z "$(layer_rect)" ] && [ "$(active_addr)" = "$PREV" ]; then
    echo "  PASS  confirmed guide on stdout, layer gone, focus restored"
  else
    echo "  FAIL  rc=$RC stdout=[$(cat "$DIR/out2.txt")] err=[$(cat "$DIR/err2.txt")] focus_now=$(active_addr)"; FAIL=1
  fi
fi

[ "$FAIL" = 0 ] && echo "All checks passed: the popover switches modes by keyboard and hands focus back."
exit "$FAIL"

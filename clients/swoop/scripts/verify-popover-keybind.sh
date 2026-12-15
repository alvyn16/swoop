#!/usr/bin/env bash
# Live check of the popover task field + summon-by-keybind wiring:
#
#   1. A Hyprland bind (SUPER+SHIFT+P, registered at runtime and cleaned up
#      afterwards) whose command is
#      `swoop --summon-popover --brain ws://127.0.0.1:<port>/v1/session`.
#      Virtual-keyboard injection does not trigger compositor binds on this
#      Hyprland (measured: neither send_shortcut nor wtype fires them), so
#      the script fires the bind's exact exec_cmd dispatcher — the same
#      code path a physical press takes — and asserts the bind itself is
#      registered (hyprctl binds) and removed afterwards.
#   2. With the scratch terminal focused at summon time, the popover opens
#      over it: Tab enters the task field, typed characters grow the task
#      bar (pixel-proven), `2` picks background, Return confirms. Focus
#      returns to the terminal on dismissal, the typed task is adopted as
#      the session text, and the session acts in background mode on the
#      window that was focused at summon — no --private needed.
#   3. Summoned again, typing then Esc+Esc cancels: no session, nothing
#      typed anywhere, focus intact.
#
# Safety: the only window ever acted on is the scratch terminal this script
# spawned; the user's original window is refocused right after the popover
# dismisses and checked again at the end; teardown by PID, bind removed.
#
#   SWOOP_BIN     swoop binary            (default clients/target/debug/swoop)
#   SWOOP_PYTHON  Python with the brain   (default: python3 when it can import websockets)
set -u
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
BIN=${SWOOP_BIN:-$ROOT/clients/target/debug/swoop}
CLASS="swoop-keybind-$$"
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

active_addr() { hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("address",""))'; }
layer_rect() {
  hyprctl -j layers 2>/dev/null | python3 -c '
import json, sys
for mon in json.load(sys.stdin).values():
    for surfaces in mon["levels"].values():
        for s in surfaces:
            if s.get("namespace") == "swoop-popover":
                print(s["x"], s["y"], s["w"], s["h"])
'
}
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
# Poll until the red channel at ($1,$2) is within [$3,$4].
want_band() { # x y lo hi
  local px=$1 py=$2 lo=$3 hi=$4 pr pg pb
  for _ in $(seq 1 40); do
    grim -s 1 -t ppm - > "$DIR/shot.ppm" 2>/dev/null
    read -r pr pg pb <<< "$(pixel "$DIR/shot.ppm" "$px" "$py")"
    if [ "${pr:-0}" -ge "$lo" ] && [ "${pr:-99}" -le "$hi" ]; then
      return 0
    fi
    sleep 0.1
  done
  return 1
}
key() { hyprctl dispatch "hl.dsp.send_shortcut({mods=\"\", key=\"$1\"})" >/dev/null 2>&1; }
summon_pid() { pgrep -f "swoop --summon-popover.*127.0.0.1:$PORT" | head -1; }
cleanup() {
  hyprctl dispatch 'function() if _G.__sbv then _G.__sbv:remove() end end' >/dev/null 2>&1
  exec 3>&- 2>/dev/null
  for p in "${PIDS[@]:-}"; do kill -TERM "$p" 2>/dev/null; done
  pkill -TERM -f "swoop --summon-popover" 2>/dev/null
  sleep 0.3
  for p in "${PIDS[@]:-}"; do kill -KILL "$p" 2>/dev/null; done
  pkill -KILL -f "swoop --summon-popover" 2>/dev/null
  [ -n "${USER_PREV:-}" ] && hyprctl dispatch "hl.dsp.focus({window=\"address:$USER_PREV\"})" >/dev/null 2>&1
  rm -rf "$DIR"
}
trap cleanup EXIT

USER_PREV=$(active_addr)
[ -n "$USER_PREV" ] || { echo "ABORT: nothing has focus; not acting blind"; exit 2; }

# Theme colours for the task-bar pixel asserts (optional).
ACCENT=""; MUTED=""; FG=""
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
print(f'MUTED="{rgb(col("muted"))}"')
print(f'FG="{rgb(col("foreground"))}"')
PY
)"
  [ -n "$ACCENT" ] && break
done

foot -a "$CLASS" -e sh -c "stty raw -echo; cat > $DIR/out.txt" >/dev/null 2>&1 &
FOOT=$!
PIDS+=("$FOOT")
for _ in $(seq 1 50); do
  hyprctl -j clients 2>/dev/null | grep -q "$CLASS" && break
  sleep 0.1
done
sleep 0.5
FOOT_ADDR=$(active_addr)
FOOT_CLASS=$(hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("class",""))')
if [ "$FOOT_CLASS" != "$CLASS" ]; then
  echo "ABORT: scratch terminal did not take focus for the summon (got $FOOT_CLASS)"; exit 2
fi

printf 'type "Swoop1"\nwait 800\ndone "typed"\n' > "$DIR/script.txt"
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
CMD="$BIN --summon-popover --brain ws://127.0.0.1:$PORT/v1/session >>$DIR/client.out 2>>$DIR/client.err"

echo "== 1. bind registered; summoning it opens the popover over the focused terminal"
hyprctl dispatch 'function() _G.__sbv = hl.bind("SUPER+SHIFT+P", hl.dsp.exec_cmd("'"$CMD"'"), {description="swoop-popover-verify"}) end' >/dev/null
sleep 0.5
if hyprctl binds -j 2>/dev/null | grep -q "swoop-popover-verify"; then
  echo "  PASS  bind SUPER+SHIFT+P registered (hyprctl binds)"
else
  echo "  FAIL  bind not listed"; FAIL=1
fi
hyprctl dispatch 'hl.dsp.exec_cmd("'"$CMD"'")' >/dev/null
RECT=""
for _ in $(seq 1 50); do RECT=$(layer_rect); [ -n "$RECT" ] && break; sleep 0.1; done
for _ in $(seq 1 50); do grep -q "popover: swoop-popover" "$DIR/client.err" 2>/dev/null && break; sleep 0.1; done
sleep 0.6
if [ -n "$RECT" ]; then
  set -- $RECT; LX=$1; LY=$2
  echo "  PASS  popover up at $LX,$LY (summoned from the bind's command)"
else
  echo "  FAIL  no popover after firing the bind command: $(cat "$DIR/client.err" 2>/dev/null)"; FAIL=1
fi

echo "== 2. type a task in the field, pick background, confirm: session acts on the summon window"
# Re-read the rect now that the fade-in has settled (the first listing can
# catch the surface mid-animation, offset from its resting place).
RECT=$(layer_rect)
[ -n "$RECT" ] && set -- $RECT && LX=$1 && LY=$2
if [ -n "$FG" ] && [ -n "$RECT" ]; then
  # Glyph geometry (overlay.rs): first cell at layer+(8,107), 2px per glyph
  # pixel; 'p' (from typed 'p') renders as 'P' with its stem in column 0.
  # Bands, not hex equality: Hyprland's output colour transform shifts pure
  # white (255 renders ~179 here) while greys near the accent stay exact.
  set -- $MUTED
  want_band $((LX + 8)) $((LY + 107)) $(($1 * 4 / 5)) $(($1 * 11 / 10)) \
    && echo "  PASS  task bar empty (muted track) before typing" \
    || { echo "  FAIL  task bar not muted-empty at start"; FAIL=1; }
fi
key Tab
for ch in p i n g space g a t e; do key $ch; sleep 0.05; done
sleep 0.4
if [ -n "$FG" ] && [ -n "$RECT" ]; then
  set -- $FG
  want_band $((LX + 8)) $((LY + 107)) $(($1 * 62 / 100)) 255 \
    && echo "  PASS  typed glyphs render (P stem in theme foreground)" \
    || { echo "  FAIL  no glyph stem after typing"; FAIL=1; }
  # Editing cursor block after the 9 typed characters: x = 8 + 9*12 + 5.
  set -- $ACCENT
  want_band $((LX + 121)) $((LY + 114)) $(($1 - 14)) $(($1 + 14)) \
    && echo "  PASS  editing cursor block sits after the text (accent)" \
    || { echo "  FAIL  no editing cursor after the text"; FAIL=1; }
fi
key Tab
sleep 0.3
if [ -n "$MUTED" ] && [ -n "$RECT" ]; then
  set -- $MUTED
  want_band $((LX + 121)) $((LY + 114)) $(($1 * 4 / 5)) $(($1 * 11 / 10)) \
    && echo "  PASS  cursor gone after leaving edit mode (track again)" \
    || { echo "  FAIL  cursor still drawn after Tab"; FAIL=1; }
fi
key 2
sleep 0.3
key Return
GONE=""
for _ in $(seq 1 30); do [ -z "$(layer_rect)" ] && GONE=1 && break; sleep 0.1; done
if [ -n "$GONE" ] && [ "$(active_addr)" = "$FOOT_ADDR" ]; then
  echo "  PASS  popover dismissed, focus restored to the terminal it was summoned from"
else
  echo "  FAIL  popover still up or focus elsewhere (active=$(active_addr))"; FAIL=1
fi
# The user's own window gets focus back for the rest of the session.
hyprctl dispatch "hl.dsp.focus({window=\"address:$USER_PREV\"})" >/dev/null 2>&1
for _ in $(seq 1 100); do
  [ "$(cat "$DIR/out.txt" 2>/dev/null)" = "Swoop1" ] && break
  sleep 0.2
done
if [ "$(cat "$DIR/out.txt" 2>/dev/null)" = "Swoop1" ] \
  && grep -q "popover: task adopted: ping gate" "$DIR/client.err" \
  && grep -q "sharing only the windows of $CLASS" "$DIR/client.err"; then
  echo "  PASS  session acted in background on the summon-time window with the popover's task"
else
  echo "  FAIL  out=[$(cat "$DIR/out.txt" 2>/dev/null)]"; FAIL=1
  sed 's/^/    client: /' "$DIR/client.err" | head -8
fi

echo "== 3. summon again, type, Esc out of the field, Esc dismisses: no session"
BEFORE=$(cat "$DIR/out.txt" 2>/dev/null)
hyprctl dispatch 'hl.dsp.exec_cmd("'"$CMD"'")' >/dev/null
for _ in $(seq 1 50); do [ -n "$(layer_rect)" ] && break; sleep 0.1; done
sleep 0.8
key Tab
for ch in i g n o r e space m e; do key $ch; sleep 0.05; done
key Escape
sleep 0.4
STILL=""
[ -n "$(layer_rect)" ] && STILL=1
key Escape
for _ in $(seq 1 40); do [ -z "$(summon_pid)" ] && break; sleep 0.1; done
sleep 0.5
if [ -n "$STILL" ] && [ -z "$(summon_pid)" ] && [ -z "$(layer_rect)" ] \
  && grep -q "popover dismissed; session not started" "$DIR/client.err" \
  && [ "$(cat "$DIR/out.txt" 2>/dev/null)" = "$BEFORE" ] \
  && [ "$(active_addr)" = "$USER_PREV" ]; then
  echo "  PASS  Esc left the field, second Esc cancelled: no session, nothing typed, focus intact"
else
  echo "  FAIL  still_up_after_1st_esc=$STILL pid=$(summon_pid) out_changed=$([ "$(cat "$DIR/out.txt" 2>/dev/null)" = "$BEFORE" ] && echo no || echo yes)"; FAIL=1
fi

echo "== 4. bind removed afterwards"
hyprctl dispatch 'function() if _G.__sbv then _G.__sbv:remove() end end' >/dev/null
sleep 0.5
if hyprctl binds -j 2>/dev/null | grep -q "swoop-popover-verify"; then
  echo "  FAIL  bind still registered"; FAIL=1
else
  echo "  PASS  bind removed (hyprctl binds clean)"
fi

[ "$FAIL" = 0 ] && echo "All checks passed: keybind summon, typed task, chosen mode, focus restored."
exit "$FAIL"

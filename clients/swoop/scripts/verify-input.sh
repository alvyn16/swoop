#!/usr/bin/env bash
# Verify Swoop's input path on a live Hyprland session.
#
# It checks the two mechanisms the client uses, against windows it creates
# itself. It composes no close op and moves no focus:
#
#   1. Shortcut delivery: send Ctrl-D to a window that is NOT focused. If that
#      process exits, the key reached a window the user was not in — the
#      property background mode rests on.
#   2. Text delivery: type a string that needs shift (uppercase, digits,
#      symbols) into another window, again without focusing it, and compare the
#      bytes that arrive. This is the case `wtype` silently dropped.
#
# Nothing you have open is typed into or focused. Teardown kills only the
# processes this script started; it never issues a window-close dispatch.
# Requires: foot, hyprctl, and a built swoop binary (see SWOOP_BIN).
set -u

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
BIN=${SWOOP_BIN:-$ROOT/clients/target/debug/swoop}
TAG=$$
A="swoop-verify-a-$TAG"
C="swoop-verify-c-$TAG"
DIR=$(mktemp -d)
PIDS=()
FAIL=0
# The window the user is in now. Spawning foot takes focus; this is what we
# give it back to, so nothing typed after this point can land in the user's app.
PREV=$(hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("address",""))')

focused() { hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("class",""))'; }
addr()    { hyprctl -j clients 2>/dev/null | python3 -c "import json,sys; print(next((c.get('address','') for c in json.load(sys.stdin) if c.get('class')=='$1'),''))"; }
cleanup() {
  for p in "${PIDS[@]:-}"; do kill -TERM "$p" 2>/dev/null; done
  sleep 0.2
  for p in "${PIDS[@]:-}"; do kill -KILL "$p" 2>/dev/null; done
  rm -rf "$DIR"
}
trap cleanup EXIT

spawn() { # class -> PID in $SPAWNED
  foot -a "$1" -e sh -c "stdbuf -o0 cat > $DIR/$1.txt" >/dev/null 2>&1 &
  SPAWNED=$!
  PIDS+=("$SPAWNED")
}
wait_for_window() {
  for _ in $(seq 1 50); do [ -n "$(addr "$1")" ] && return 0; sleep 0.1; done
  return 1
}
spawn "$A"; wait_for_window "$A" || { echo "  ABORT  no scratch window appeared"; exit 2; }
PID_A=$SPAWNED
spawn "$C"; wait_for_window "$C" || { echo "  ABORT  no scratch window appeared"; exit 2; }
PID_C=$SPAWNED

ok()  { printf '  PASS  %s\n' "$1"; }
bad() { printf '  FAIL  %s\n' "$1"; FAIL=1; }

# Give focus back to whatever had it before we spawned anything, and refuse to
# continue if it did not land: from here on the user's window is theirs.
restore() {
  if [ -z "$PREV" ]; then
    echo "  ABORT  nothing had focus before the scratch windows; not typing blind"
    exit 2
  fi
  hyprctl dispatch "hl.dsp.focus({window=\"address:$PREV\"})" >/dev/null 2>&1
  sleep 0.4
}

# The whole safety contract: we never take focus, so we can never type into
# anything the user is doing.
restore
if [ "$(focused)" = "$A" ] || [ "$(focused)" = "$C" ]; then
  echo "  ABORT  a scratch window has focus. Someone else is at the keyboard; sending nothing."
  exit 2
fi

echo "== 1. a shortcut reaches a window that is not focused"
echo "  focus is $(focused) (not ours)"
hyprctl dispatch "hl.dsp.send_shortcut({mods=\"CTRL\", key=\"d\", window=\"class:$A\"})" >/dev/null 2>&1
for _ in $(seq 1 25); do kill -0 "$PID_A" 2>/dev/null || break; sleep 0.1; done
if kill -0 "$PID_A" 2>/dev/null; then
  bad "Ctrl-D did not reach $A (still running): shortcuts would need focus"
else
  ok "Ctrl-D reached $A (not focused) and its process exited"
fi

echo "== 2. text that needs shift types into a window that is not focused"
# Closing the first window may have moved focus; put it back.
restore
if [ "$(focused)" = "$C" ]; then
  echo "  ABORT  the text window has focus; sending nothing."
  exit 2
fi
TEXT=$'Swoop 1!_+?~ (A)'
# The client's own text path: keys::text_keys + lua::type_keys + send_shortcut.
if ! "$BIN" type "$C" "$TEXT"$'\n' >/dev/null 2>"$DIR/err.txt"; then
  bad "swoop type failed: $(cat "$DIR/err.txt")"
else
  WANT=$(printf '%s\n' "$TEXT" | wc -c)
  for _ in $(seq 1 40); do
    HAVE=$(wc -c < "$DIR/$C.txt" 2>/dev/null || echo 0)
    [ "$HAVE" -ge "$WANT" ] && break
    sleep 0.1
  done
  GOT=$(cat "$DIR/$C.txt" 2>/dev/null)
  if [ "$GOT" = "$TEXT" ]; then
    ok "typed [$TEXT] into $C (not focused), byte for byte"
  else
    bad "typed [$TEXT], arrived [$GOT]"
  fi
fi

echo
if [ "$FAIL" = 0 ]; then
  echo "All checks passed: shortcuts and shifted text reach a window the user is not in."
else
  echo "Some checks failed: see above. Attach this output to an issue."
fi
exit "$FAIL"

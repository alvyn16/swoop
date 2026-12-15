#!/usr/bin/env bash
# Verify Swoop's input path on a live Hyprland session.
#
# It checks the two mechanisms the client uses, against windows it creates
# itself. Nothing you have open is typed into, focused, or closed:
#
#   1. Shortcut delivery: send Ctrl-D to a window that is NOT focused, and
#      check that window closes while the focused one stays alive. This is the
#      property background mode depends on.
#   2. Text delivery: focus our own window, type through wtype, and check the
#      bytes that arrive.
#
# Every dispatch asserts that the focused window is one of ours first, and the
# trap kills our windows on any exit. Requires: foot, grim not needed, wtype,
# hyprctl.
set -u
A=swoop-verify-a
B=swoop-verify-b
DIR=$(mktemp -d)
FAIL=0

focused() { hyprctl -j activewindow 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("class",""))'; }
alive()   { hyprctl -j clients 2>/dev/null | python3 -c "import json,sys; print(any(c.get('class')=='$1' for c in json.load(sys.stdin)))"; }
close()   { hyprctl dispatch "hl.dsp.window.close({class=\"$1\"})" >/dev/null 2>&1; }
cleanup() { close "$A"; close "$B"; rm -rf "$DIR"; }
trap cleanup EXIT

spawn() { foot -a "$1" -e sh -c "cat > $DIR/$1.txt" >/dev/null 2>&1 & sleep 1.2; }

ok()  { printf '  PASS  %s\n' "$1"; }
bad() { printf '  FAIL  %s\n' "$1"; FAIL=1; }

assert_ours() {
  case "$(focused)" in
    "$A"|"$B") return 0 ;;
    *) printf '  ABORT  focused window is "%s", not ours. Sending nothing.\n' "$(focused)"; exit 2 ;;
  esac
}

echo "== 1. shortcut delivery to a window that does not have focus"
spawn "$A"
spawn "$B"
[ "$(alive "$A")" = "True" ] && [ "$(alive "$B")" = "True" ] || { echo "  ABORT  scratch windows did not appear"; exit 2; }
echo "  focused: $(focused) (B)"
assert_ours

# The exact expression the client builds: lua::send_shortcut("CTRL","d","class:A")
hyprctl dispatch "hl.dsp.send_shortcut({mods=\"CTRL\", key=\"d\", window=\"class:$A\"})" >/dev/null 2>&1
sleep 1.2
if [ "$(alive "$A")" = "False" ] && [ "$(alive "$B")" = "True" ]; then
  ok "Ctrl-D reached $A (not focused) and closed it; $B untouched"
elif [ "$(alive "$A")" = "True" ]; then
  bad "Ctrl-D did not reach $A: shortcuts need focus, so background mode needs AT-SPI"
else
  bad "both windows went away; the shortcut was not targeted"
fi

echo "== 2. text through wtype"
spawn "$A"
assert_ours
if [ "$(focused)" != "$A" ]; then
  hyprctl dispatch "hl.dsp.focus({window=\"class:$A\"})" >/dev/null 2>&1
  sleep 0.5
fi
assert_ours
printf 'swoop typed this' | wtype -; sleep 0.3
hyprctl dispatch "hl.dsp.send_shortcut({mods=\"CTRL\", key=\"d\", window=\"class:$A\"})" >/dev/null 2>&1
sleep 0.8
got=$(cat "$DIR/$A.txt" 2>/dev/null)
if [ "$got" = "swoop typed this" ]; then
  ok "wtype delivered the exact bytes"
else
  bad "wtype delivered [$got]"
fi

echo
if [ "$FAIL" = 0 ]; then
  echo "All checks passed: shortcuts are targeted and text types."
else
  echo "Some checks failed: see above. Attach this output to an issue."
fi
exit "$FAIL"

# Swoop

A fork of [Freefall](https://github.com/walidboulanouar/freefall) for Omarchy:
Arch + Hyprland, Wayland only.

Slice 3b is in. Dry-run is still the default; with `--mode background --private
NAME` it acts in that one app, three ways:

- **Shortcuts and text** through Hyprland's own `hl.dsp.send_shortcut`,
  addressed at the window, so neither takes focus from what you are doing. Text
  is typed one key stroke per character (`keys::text_keys`), because `wtype`
  silently types nothing for uppercase, digits and symbols on this build.
- **Element actions** through AT-SPI: `press #N`, `type #N "..."` and `focus #N`
  call `Action.DoAction`, `EditableText.InsertText` and `Component.GrabFocus` on
  the object itself. No pointer, no focus, and it works in a window you are not
  looking at. See [Accessibility](#accessibility).
- **The companion overlay** (slice 4, in progress): `swoop overlay` shows a
  small theme-coloured layer-shell indicator that never takes focus or
  keyboard, and stops cleanly on SIGTERM or `--hold-ms`. An acting session
  (`--mode background --text ...`) raises it automatically for the task's
  life and signals it away on exit (bounded by `--seconds`; disable with
  `SWOOP_NO_OVERLAY=1`). `swoop popover` summons a keyboard-interactive
  mode switcher (1/2/3 or arrows, Enter confirms to stdout, Esc dismisses);
  it holds the keyboard while up and gives focus back on dismissal.
  `--summon-popover` wires it into launch: before connecting, the popover
  chooses the session mode (Esc cancels the launch) and its Tab-editable
  task field supplies the session text when no `--text` was given; with no
  `--private`, it acts on the window focused at summon time. Bind it, e.g.
  in Hyprland's Lua config:
  `hl.bind("SUPER+SHIFT+P", hl.dsp.exec_cmd("swoop --summon-popover"))`
  (add `--brain URL` for a non-default brain). Opt-in because
  an uninvited popover would grab the keyboard — the companion is the only
  surface shown unasked.
- **Clicks by coordinate** are drive-only: Hyprland has no pointer
  dispatcher to target a window with, and the virtual pointer it offers
  (`swoop globals virtual`) drives the one visible cursor. Drive mode
  therefore asks for explicit consent first (`--mode drive` prompts:
  type DRIVE, or set `SWOOP_DRIVE_CONSENT=1`), then clicks/scrolls go
  through that virtual pointer with buttons released on stop. Background
  mode still refuses coordinates; `press #N` is its click. See
  `scripts/verify-drive.sh` and the FORK.md finding.

Stop is a socket, not a key grab: bind it in your Hyprland config.

```text
bind = SUPER, Escape, exec, /path/to/swoop stop
```

Type into a window without focusing it (this is also how the live check drives
the text path):

```sh
./clients/target/debug/swoop type zen 'hello'
```

Verify the input path on your own session without letting it touch your apps:

```sh
clients/swoop/scripts/verify-input.sh
```

Read an app's elements, or check the whole accessibility path on a GTK4 window
this script spawns (and, with a brain on hand, has that brain type into it):

```sh
./clients/target/debug/swoop ax zen          # numbered elements, read only
clients/swoop/scripts/verify-ax.sh
```

Dictate one phrase (the brain transcribes with its configured STT —
`whisper-local` keeps audio on this machine) and hear it become a task:

```sh
clients/swoop/scripts/verify-voice.sh
swoop voice --seconds 3 --brain ws://127.0.0.1:8765/v1/session   # speak now
```

Push-to-talk is the press/release pair (`voice-start` spawns the recorder
detached and remembers it in the runtime dir; `voice-stop` finishes and
sends). Bind them in Hyprland's Lua config:

```lua
hl.bind("SUPER+SHIFT+V", function() hl.dispatch(hl.dsp.exec_cmd("swoop voice-start")) end)
hl.bind("SUPER+SHIFT+V", function() hl.dispatch(hl.dsp.exec_cmd("swoop voice-stop")) end, { release = true })
```

`scripts/verify-voice-ptt.sh` proves the split (stand-in recorder for the
phrase, real pw-record for the live path, stray release refused).

And the keyboard path end to end — scripted brain, private capture, text into a
window that never has focus, and `swoop stop` ending a 60 s wait:

```sh
clients/swoop/scripts/verify-e2e.sh
clients/swoop/scripts/verify-return.sh   # plain press return, gate floor cleared
clients/swoop/scripts/verify-overlay.sh  # companion surface: visible, no focus, clean stop
clients/swoop/scripts/verify-overlay-session.sh  # companion tracks an acting session
clients/swoop/scripts/verify-popover.sh  # mode switcher: keyboard, theme colours, focus back
clients/swoop/scripts/verify-popover-session.sh  # popover chooses the mode at launch
clients/swoop/scripts/verify-popover-keybind.sh  # bind summon + typed task field
clients/swoop/scripts/verify-change-gated.sh # static screen: heartbeats, not JPEGs
clients/swoop/scripts/verify-multi-monitor.sh # target on a second output still acts
clients/swoop/scripts/verify-drive.sh   # consented drive click presses a real button
```

The client string in `session.create` is `freefall-linux/swoop-0.1`, not
`swoop/0.1`: core's `platform_of` reads the part before the slash to declare
`platform: "linux"`, and the brain picks its keyboard dialect (`ctrl` vs `cmd`)
from that. An unrecognised name leaves platform unset, the brain assumes its
own OS, and every `press cmd+t` it plans is a no-op here.

```
cargo build --manifest-path clients/Cargo.toml -p swoop
cargo test  --manifest-path clients/Cargo.toml -p swoop
./clients/target/debug/swoop --brain ws://127.0.0.1:8765/v1/session \
  --text "scroll down" --seconds 10
```

Run the brain with `freefall serve --provider <vendor:model>`, or offline with
the scripted model:

```
python clients/scripts/fake_brain.py --data-dir /tmp/fake-brain   # prints PORT <n>
./clients/target/debug/swoop --brain ws://127.0.0.1:<n>/v1/session --text "scroll down"
```

## Why not the portal

Upstream's Wayland backends go through the ScreenCast and RemoteDesktop
portals. That is the portable answer and the right one for a generic Linux
client. Omarchy is not generic: it is Hyprland, and Hyprland implements
wlr-screencopy, which `grim` drives with no consent dialog per run.

`hyprctl -j` supplies monitors and windows; `/proc` supplies process identity.
Window rects are in points, so a full-screen grab uses `grim -s 1` and every
frame pixel is one point — no scale mapping between what the model sees and
where a click lands. A scaled output makes that easy to get wrong: Hyprland
reports the physical size (1920x1080) plus a scale (1.25), while its own layout
is 1536x864. `capture.rs` derives the logical size, asks grim for logical
pixels, and fails closed if the frame size and the monitor disagree.

Display selection: a bound target's monitor is ordered first (the session
always asks for display 1), so a target on a second output captures and
acts like a first-output one.

Unchanged frames are gated: the fitted frame is hashed, and an identical
repeat (same display, region, owner, size) goes out as a heartbeat meta
only — no JPEG re-sent. `SWOOP_CAPTURE_LOG=1` logs every capture decision.

Private frames are one `grim -T` per toplevel of the bound app. Those come back
in physical pixels, so they are composed at the output scale onto a canvas the
size of the plan's region; the core's region-to-frame mapping is what keeps
points and pixels in step. Publicly, the promise is the same either way: a
Private frame contains only that app's own surfaces.

Measured on an integrated GPU at 1920x1080: 24 ms per frame, 6 MB PPM in
memory, downscaled and JPEG-encoded before it goes on the wire.

## What is refused on purpose

- **Private mode via the portal.** Not used. The ScreenCast window source will
  not say which process owns the picked window, so trusting it would fail open.
  Private frames are built from the bound app's own toplevels instead
  (`grim -T` per window, composed at the window's coordinates), which cannot
  include a notification, the dock, or another window even when they are drawn
  on top.
- **Acting.** `--mode background` and `drive` refuse without a target app
  (`--private NAME`), and refuse without a bound stop socket. Those are the two
  things that keep acting safe, so the refusal is the feature.
- **Elements that cannot be placed.** An AT-SPI toplevel is matched to a
  Hyprland window of the same process by size and title, or by a unique size
  when the title changed. A toplevel that does not match is not walked: listing
  elements at coordinates we cannot place would be worse than listing none, and
  the planner then acts by coordinate. Two windows of one process with the same
  size and no title match are refused for the same reason.

## Accessibility

The walk is upstream's (`clients/linux/src/atspi.rs`): only the bound process's
own D-Bus connections are read (pid plus `/proc` start time), password text is
never read, hidden subtrees are skipped, and the walk is capped. What is new
here is the coordinate correction, and it is not cosmetic.

**AT-SPI screen coordinates are meaningless on Wayland.** A Wayland client
cannot know where its surface is, so GTK4 answers `GetExtents(SCREEN)` with
`(0, 0, w, h)` for every element. Measured on this machine, one GTK4 window:

```text
entry    SCREEN 0,0,744x34    WINDOW 12,12,744x34
button   SCREEN 0,0,744x34    WINDOW 12,54,744x34
label    SCREEN 0,0,744x18    WINDOW 12,96,744x18
```

A Private frame's region starts at the app's own window, so `SCREEN` extents
would be negative, and the core drops an element whose centre is outside the
frame — every element, silently. `swoop` reads `WINDOW` extents and adds the
toplevel's position, which Hyprland does know (`hyprctl -j clients`); an
XWayland window is left alone because an X11 client does know its position. The
result for the same window at `768,26`: field at `12,12` (screen `780,38`),
button at `12,54` (screen `780,80`). Two windows of one process are placed
separately, each at its own origin.

Two smaller things found the same way:

- GTK4 exposes a `GtkEntry` as AT-SPI role "text box", which upstream's role map
  does not know: the text field arrived as a generic group and could never be
  typed into. `ax::walk_role_name` maps it to "entry" before the walk.
- Chromium only builds its tree when started with
  `--force-renderer-accessibility` (setting `org.a11y.Status.IsEnabled` after it
  is running, or toggling it, does not wake it). Firefox and Zen expose theirs
  when `IsEnabled` is true. GTK4 apps need no flag.

Reading a tree is not free: one `hyprctl -j clients` plus several D-Bus calls
per node, capped at 1.5 s per call so a busy app cannot stall the client. A
13-element Chromium window took 227 ms; the GTK4 probe, 4 elements, 30 ms.

**One gate consequence.** Element lines name their target, so they never ask.
A plain `press return`/`press space`, or plain typed text containing a space,
needs the focused element named: the gate floors it as "the focused element is
unknown", asks, and a headless client denies by design. The client now reports
focus in `client.state` (`ax_focus`, Swift parity) from the tree it already
reads — where the toolkit discloses it while unfocused. Chromium does
(plain type + plain Return proven live by `scripts/verify-return.sh`); GTK4
does not and foot exposes no tree at all, so there the element idiom stands:
`type #N "..."`, then `press return`, or `press #N`. See the FORK.md finding.

## Why not wtype

`wtype` is the usual answer for typing on Wayland, and it is the reason this
fork types through Hyprland instead. Measured here (wtype 0.4, Hyprland 0.57,
US layout): uppercase, digits and symbols arrive as **nothing** — `wtype` exits
0 with empty stderr. `printf 'Hello 1!' | wtype -` typed zero bytes; only plain
lowercase survived. `-M ctrl -k d` works, `-M shift -k a` types `a`, and
`hl-virtual-keyboard-fcitx5` is in the device list, so the input method is the
suspect.

A text path that silently drops characters is worse than none: the brain would
believe it typed a password or a path. So each character is mapped to a physical
key and `SHIFT` where needed, and sent through the same targeted dispatcher as a
shortcut. Anything off the US layout is refused with a reason rather than typed
wrong (compose and IME are slice 3c).

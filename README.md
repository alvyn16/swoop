# Swoop

A voice and screen agent for [Omarchy](https://omarchy.org): Arch + Hyprland,
Wayland only. You say what you want; it looks at your screen, plans a line at a
time, and does it — through your apps, without taking your pointer.

Swoop is a fork of [Freefall](https://github.com/walidboulanouar/freefall) (MIT),
retargeted from macOS to Omarchy. The brain, the protocol and the safety gate are
upstream's and stay mergeable; the client is new.

**Status: slice 3b.** Dry-run is the default and posts nothing. With
`--mode background --private NAME` it acts in that one app: shortcuts and text
through Hyprland's own injection (addressed at the window, so neither takes
focus), and element actions through AT-SPI (press, type and focus on the
element, no pointer). Private mode captures that app's own windows (`grim -T`),
so its frames cannot contain another window at all. A stop socket is bound to a
key. See [FORK.md](FORK.md) and [clients/swoop](clients/swoop).

## Install on Omarchy

```sh
cd packaging && makepkg -si   # builds swoop 0.1.0 from the v0.1.0 tag tarball
```

That installs `/usr/bin/swoop`, a launcher entry and the icon. The desktop
entry opens a terminal on `swoop --help` for now (the launcher popover is
slice 4); the binary is the terminal client in the next section.

## Try it

```sh
cargo build --manifest-path clients/Cargo.toml -p swoop

# a brain, offline, with the scripted model (prints a port)
python clients/scripts/fake_brain.py --data-dir /tmp/swoop-brain

# the client, dry run: real frames, nothing touched
./clients/target/debug/swoop --brain ws://127.0.0.1:<port>/v1/session \
  --text "scroll down" --seconds 10
```

Check the acting paths live, on windows the scripts spawn themselves (focus is
given back, teardown is by PID, nothing of yours is touched):

```sh
clients/swoop/scripts/verify-input.sh   # shortcuts + shifted text, no focus
clients/swoop/scripts/verify-ax.sh      # AT-SPI elements, Return, press
clients/swoop/scripts/verify-e2e.sh     # scripted brain -> keyboard -> stop
clients/swoop/scripts/verify-return.sh  # plain press return (focus reported)
clients/swoop/scripts/verify-overlay.sh # companion surface: visible, no focus, clean stop
clients/swoop/scripts/verify-overlay-session.sh # companion up while acting, gone on stop
clients/swoop/scripts/verify-popover.sh # mode-switch popover: keyboard + focus restored
clients/swoop/scripts/verify-popover-session.sh # popover picks the mode at launch
clients/swoop/scripts/verify-popover-keybind.sh # keybind summon + typed task
clients/swoop/scripts/verify-voice.sh   # dictated phrase -> whisper-local -> task
clients/swoop/scripts/verify-voice-ptt.sh # press/release push-to-talk split
clients/swoop/scripts/verify-change-gated.sh # static screen held as heartbeats
clients/swoop/scripts/verify-multi-monitor.sh # second-output target captures + acts
clients/swoop/scripts/verify-drive.sh   # drive clicks behind terminal consent
clients/swoop/scripts/verify-safety.sh  # dangerous actions denied by the gate
```

With a real model, run the brain from the Python package:

```sh
uv venv && uv pip install -e .
freefall serve --provider openrouter:anthropic/claude-haiku-5.5
./clients/target/debug/swoop --brain ws://127.0.0.1:8765/v1/session --text "open the browser and search for lunch spots"
```

## Why it is fast enough to feel like a tool

- **No screen-share prompt.** Hyprland implements wlr-screencopy, so frames come
  from `grim` with no portal dialog on every run. 1920x1080 in 24 ms here.
- **Frames and points are the same grid.** Hyprland and grim both speak logical
  pixels, so one frame pixel is one screen point: no scale math between what the
  model sees and where a click lands. The client fails closed if that ever stops
  being true.
- **The planner streams.** The brain writes one command per line and each line
  runs as it completes, so the first click happens while the second is still
  being written.

## Stopping it

One key, bound in your Hyprland config:

```text
bind = SUPER, Escape, exec, /path/to/swoop stop
```

Upstream stops on Esc twice, which needs a global input hook that Wayland does
not have. Grabbing Esc compositor-wide would take it from every app, so the
stop is a socket instead.

## What is not built yet

Clicks by coordinate (a virtual pointer needs drive mode, and drive needs the
app's consent flow), the overlay companion, and voice. Accessibility is wired:
element actions go through AT-SPI, and the client translates AT-SPI's
window-local extents to the screen, because a Wayland client cannot know where
its own window is.

## Permissions and privacy

Nothing is captured until you start the client, and it says what it is sharing
and with whom before the first frame. Frames go only to the brain you point it
at; keep that on loopback or a machine you trust. No telemetry.

## Credits

[Freefall](https://github.com/walidboulanouar/freefall) by Walid Boulanouar and
contributors, MIT. `LICENSE` is theirs and stays theirs. The macOS app, Windows
client and `clients/linux` are upstream code, unmodified.

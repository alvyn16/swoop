# Swoop

A voice and screen agent for [Omarchy](https://omarchy.org): Arch + Hyprland,
Wayland only. You say what you want; it looks at your screen, plans a line at a
time, and does it — through your apps, without taking your pointer.

Swoop is a fork of [Freefall](https://github.com/walidboulanouar/freefall) (MIT),
retargeted from macOS to Omarchy. The brain, the protocol and the safety gate are
upstream's and stay mergeable; the client is new.

**Status: slice 1, dry run.** It captures your screen and reports what it *would*
click. It types and clicks nothing yet. See [FORK.md](FORK.md) for the plan and
[clients/swoop](clients/swoop) for the client.

## Try it

```sh
cargo build --manifest-path clients/Cargo.toml -p swoop

# a brain, offline, with the scripted model (prints a port)
python clients/scripts/fake_brain.py --data-dir /tmp/swoop-brain

# the client, dry run: real frames, nothing touched
./clients/target/debug/swoop --brain ws://127.0.0.1:<port>/v1/session \
  --text "scroll down" --seconds 10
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

## What is not built yet

Acting (`wtype`, `hyprctl dispatch`, AT-SPI, a stop monitor), the overlay
companion, and voice. `--mode background` refuses rather than pretending.
Private mode (one app only) refuses too: Hyprland's portal will not say which
process owns the window you pick, so a "Private" frame could contain anything.

## Permissions and privacy

Nothing is captured until you start the client, and it says what it is sharing
and with whom before the first frame. Frames go only to the brain you point it
at; keep that on loopback or a machine you trust. No telemetry.

## Credits

[Freefall](https://github.com/walidboulanouar/freefall) by Walid Boulanouar and
contributors, MIT. `LICENSE` is theirs and stays theirs. The macOS app, Windows
client and `clients/linux` are upstream code, unmodified.

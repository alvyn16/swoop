# Swoop

A fork of [Freefall](https://github.com/walidboulanouar/freefall) for Omarchy:
Arch + Hyprland, Wayland only.

Slice 3 is in. Dry-run is still the default; with `--mode background --private
NAME` it acts in that one app. Shortcuts *and* text go through Hyprland's own
`hl.dsp.send_shortcut`, addressed at the window, so neither one takes focus from
what you are doing. Text is typed one key stroke per character
(`keys::text_keys`), because `wtype` silently types nothing for uppercase,
digits and symbols on this build. Clicks are refused — Hyprland exposes no
pointer dispatcher, and a background click needs an AT-SPI element action,
which is slice 3b.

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
- **Accessibility.** `act` refuses because AT-SPI is not wired, and `tree`
  answers with an empty table. The brain asks every session; an error there
  aborts the whole task, while an empty table makes the planner use
  coordinates. Returning elements that cannot be read would be the lie.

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

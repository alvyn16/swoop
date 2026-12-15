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
Coordinates in `hyprctl` output and pixels in `grim` output are both logical, so
one frame pixel is one screen point — no scale mapping between what the model
sees and where a click lands. That equivalence is checked in `capture.rs` and
fails closed if grim ever returns a size the monitor does not report.

Measured on an integrated GPU at 1920x1080: 24 ms per frame, 6 MB PPM in
memory, downscaled and JPEG-encoded before it goes on the wire.

## What is refused on purpose

- **Private mode.** Upstream gets one app's windows from X11 Composite (X11
  only) or from the portal's window source, where the compositor streams one
  window. Hyprland's portal will not say which process owns the picked window,
  so a "Private" frame could contain anything. Capturing the whole screen and
  calling it Private would be a lie; `grab` returns an error instead.
- **Acting.** `--mode background` and `drive` refuse without a target app
  (`--private NAME`), and refuse without a bound stop socket. Those are the two
  things that keep acting safe, so the refusal is the feature.
- **Accessibility.** `tree`/`act` report that AT-SPI is not wired; the planner
  acts by coordinates rather than on numbers that mean nothing.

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

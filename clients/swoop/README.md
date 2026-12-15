# Swoop

A fork of [Freefall](https://github.com/walidboulanouar/freefall) for Omarchy:
Arch + Hyprland, Wayland only.

Slice 3 is in. Dry-run is still the default; with `--mode background --private
NAME` it acts in that one app: shortcuts through Hyprland's own injection
(targeted at the window, no focus change) and text through `wtype`. Clicks are
refused — Hyprland exposes no pointer dispatcher, and a background click needs
an AT-SPI element action, which is slice 3b.

Stop is a socket, not a key grab: bind it in your Hyprland config.

```text
bind = SUPER, Escape, exec, /path/to/swoop stop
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
- **Acting.** `--mode background` and `drive` return an error until slice 3
  wires `wtype` and `hyprctl dispatch`, and until a stop monitor exists. The
  core already refuses acting modes with no stop monitor, which is the right
  default for a build that cannot act.
- **Accessibility.** `tree`/`act` report that AT-SPI is not wired; the planner
  acts by coordinates rather than on numbers that mean nothing.

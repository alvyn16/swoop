# Fork notes

Fork of [freefall](https://github.com/walidboulanouar/freefall) (MIT), retargeted from
macOS to Omarchy (Arch + Hyprland, Wayland only). Upstream: `git remote -v`.

## Rule: upstream dirs stay byte-identical

`src/freefall/`, `protocol/`, `app/`, `tests/`, `clients/core/`, `clients/windows/`
are upstream-owned. We do not reformat, rebrand or rename inside them, so
`git merge upstream/main` stays conflict-free and we keep their protocol tests
and safety gate for free.

Our work lives in:

- `clients/omarchy/` — the client: capture, input, overlay UI, voice.
- `clients/linux/` — read as reference (portal/X11 backends); copy code out of it
  rather than editing it.
- `README.md`, `docs/` — our surface. Keep `LICENSE` and its copyright notice.
- `assets/` — ours.

Rebrand only the user-facing strings. Brain, crate names and `freefall` CLI stay
as upstream names; forking is not a rename refactor.

## What already exists and is reused, not rewritten

| Piece | Where | State |
|---|---|---|
| Brain: planner loop, safety gate, providers, MCP | `src/freefall/` | installs and runs on Linux today |
| Protocol + JSON Schema | `protocol/` | versioned, tested |
| Shared client core: session, protocol, safety, privacy, fakes | `clients/core/` | 69 tests green on this box |
| Wayland capture/input via portals | `clients/linux/` | builds with `--features pipewire`; runtime untested on Wayland |
| AT-SPI background mode | `clients/linux/src/atspi*` | pure-tested, real app coverage unproven |

## What we build

1. **Capture that needs no portal dialog.** Hyprland exposes wlr-screencopy
   (`grim` uses it) and `hyprctl`. A personal/Omarchy build can take frames
   directly, ~1-2 fps change-gated, with no screen-share consent each run.
2. **Input that doesn't move the user's pointer.** `wtype` (virtual-keyboard) and
   `hyprctl dispatch` for focus/keys; virtual-pointer for clicks. Drive mode
   (real pointer) stays opt-in.
3. **Overlay UI.** Companion at the action site, popover for mode + task,
   confirmation pill. See the toolkit decision below.
4. **Voice.** Push-to-talk on a Hyprland keybind, mic -> brain (`input.audio.*`),
   local whisper.cpp for STT, spoken replies via a local TTS. This is the single
   biggest gap: the Linux client sends no audio at all.
5. **Safety, adapted.** No "Esc twice" (Wayland global keys are awkward): a
   `hyprctl`-bound stop, plus pointer-touch pause where it applies.

## Non-goals

- X11, GNOME, KDE. Omarchy only. Windows/macOS upstream clients stay untouched.
- Generic distribution. Users install through Omarchy's package story, not a
  self-built DMG equivalent.
- Feature parity with the macOS app at launch. Dry-run, guide and background
  first; drive mode later.

## Slices

| # | Slice | Done when |
|---|---|---|
| 0 | Fork, decisions, build | `omarchy` branch, this file, brain runs — **done** |
| 1 | Skeleton client: connect, capture, observe, dry-run only | real frames reach the brain, nothing posted — **done**, 10 tests, 24 ms/frame |
| 2 | Capture polish: change-gated, multi-monitor, Private mode | frames only when the screen changed; Private fails closed or works |
| 3 | Act: `wtype` + `hyprctl` keys, AT-SPI, stop monitor | types into the focused window without moving the pointer |
| 4 | Overlay: companion + popover + mode switch | visible, theme-aware, stops cleanly |
| 5 | Voice: PTT keybind, mic -> brain, local STT | "scroll down" by voice, no key on the model |
| 6 | Safety pass + packaging | irreversible-action gate verified; installable |

## Measured on this machine

- grim 1920x1080 PPM: 24 ms, ~6 MB, logical pixels — 1:1 with screen points.
- `cargo build -p freefall-omarchy`: clean; `cargo test`: 10 passed; clippy clean.
- Dry run against the scripted brain: session established, command accepted,
  nothing posted.
- `hdmi`/`scale`: Hyprland reports logical size (1920x1080 at scale 1.25) and
  grim returns that same size, so no frame/point mapping is needed. Verified,
  because a mismatch here sends every click to the wrong place.


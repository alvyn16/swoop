# Swoop — fork notes

A fork of [freefall](https://github.com/walidboulanouar/freefall) (MIT), retargeted from
macOS to Omarchy (Arch + Hyprland, Wayland only). Upstream: `git remote -v`.

Swoop: a canopy swoop is fast, low, precise, and ends exactly on the target —
which is the whole claim. It keeps the skydiving metaphor the fork came from and
was free on GitHub.

Names we keep from upstream: the `freefall` brain package, the `freefall-linux`
client base string, the `clients/` layout. Forking is not a rename refactor; the
rebrand is the binary, the repo and the launcher entry.

## Gotcha: the client string

`core::protocol::platform_of` maps `freefall-linux/…` to `platform: "linux"` and
anything else to nothing. With no platform, the brain assumes its own OS, which
`platforms.local_platform()` reports as macOS on Linux, so the planner writes
`press cmd+t` and nothing happens on Hyprland. The client therefore declares
itself `freefall-linux/swoop-0.1`, and a test fails if that ever stops yielding
`linux`. Upstreamable fix: let `platform_of` accept any `…-linux` base, or have
the client send `platform` explicitly.

## Rule: upstream dirs stay byte-identical

`src/freefall/`, `protocol/`, `app/`, `tests/`, `clients/core/`, `clients/windows/`
are upstream-owned. We do not reformat, rebrand or rename inside them, so
`git merge upstream/main` stays conflict-free and we keep their protocol tests
and safety gate for free.

Our work lives in:

- `clients/swoop/` — the client: capture, input, overlay UI, voice.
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
| 0 | Fork, decisions, build | `swoop` branch, this file, brain runs — **done** |
| 1 | Skeleton client: connect, capture, observe, dry-run only | real frames reach the brain, nothing posted — **done**, 10 tests, 24 ms/frame |
| 2 | Capture polish: change-gated, multi-monitor, Private mode | frames only when the screen changed; Private fails closed or works |
| 3 | Act: shortcuts, text, stop key | `hl.dsp.send_shortcut` reaches the target window; `wtype` types; one stop key kills a session — **code done**, 29 tests, live check pending |
| 3b | Pointer: AT-SPI element actions, or virtual-pointer clicks | a click lands without an element tree, or background clicks go through AT-SPI |
| 4 | Overlay: companion + popover + mode switch | visible, theme-aware, stops cleanly |
| 5 | Voice: PTT keybind, mic -> brain, local STT | "scroll down" by voice, no key on the model |
| 6 | Safety pass + packaging | irreversible-action gate verified; installable |

## Measured on this machine

- grim 1920x1080 PPM: 24 ms, ~6 MB, logical pixels — 1:1 with screen points.
- `cargo build -p swoop`: clean; `cargo test`: 11 passed; clippy clean.
- Dry run against the scripted brain: session established, command accepted,
  nothing posted.
- `hdmi`/`scale`: Hyprland reports logical size (1920x1080 at scale 1.25) and
  grim returns that same size, so no frame/point mapping is needed. Verified,
  because a mismatch here sends every click to the wrong place.


## Findings, with how they were established

- **`wtype` drops shift on this build.** `-M shift -k a -m shift` types `a`;
  four spellings tried, `-M ctrl -k d` works. The keyboard device list includes
  `hl-virtual-keyboard-fcitx5`, so the input method is the suspect. Consequence:
  shortcuts must not go through `wtype`.
- **Hyprland 0.57 has a Lua dispatch API**, and it is strictly better for us.
  `hl.dsp.send_shortcut({mods="SUPER", key="t", window="class:zen"})` addresses a
  window directly. `mods` is a **string** (`"CTRL SHIFT"`), not a table; a table
  is rejected with `'mods' is required`. `window` takes `class:NAME`, and
  `hl.dsp.focus({window=…})` moves focus.
  Established by dispatching at a window that does not exist with an invalid
  keysym, so no input could land anywhere, and reading the error text.
- **There is no pointer dispatcher.** `hl.dsp.cursor` is only
  `{move, move_to_corner}`. A click needs a virtual pointer (which moves the
  visible cursor, so never in background mode) or an AT-SPI element action.
- **No headless Hyprland here.** `WLR_BACKENDS=headless` reaches
  `CBackend::create() failed`, so input cannot be tested in a throwaway
  compositor; `clients/swoop/scripts/verify-input.sh` is the live check, and it
  only ever types into windows it spawns.

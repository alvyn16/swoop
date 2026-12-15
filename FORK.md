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

**Deliberate deviations (the ax_focus patch; the audio send patch).** Plain `press return` could
never succeed against the shipped brain (see the gate-floor finding): core's
`ClientState` had no `ax_focus` field and no Rust client ever sent
`client.state`. The fork therefore carries a minimal Swift-parity patch in the
otherwise byte-identical dirs: `clients/core` (the `ax_focus` field, an
`AxNode.focused` flag, the session deriving and sending it), `clients/linux`
(the walk surfaces AT-SPI's FOCUSED bit), and `clients/windows` (one literal).
It is additive and shaped exactly like the Swift app's, so it is upstreamable
as-is; if upstream lands `ax_focus`, drop the fork's copy at the merge. Do not
extend this deviation without recording it here the same way. The second,
smaller one is slice 5's: core gained `send_audio_chunk`/`send_audio_end`
(the wire shape already existed; no Rust client could send audio), and
`clients/scripts/fake_brain.py` gained a `--stt` flag so the harness can
run real local STT. Both additive, both upstreamable the same way.

## What already exists and is reused, not rewritten

| Piece | Where | State |
|---|---|---|
| Brain: planner loop, safety gate, providers, MCP | `src/freefall/` | installs and runs on Linux today |
| Protocol + JSON Schema | `protocol/` | versioned, tested |
| Shared client core: session, protocol, safety, privacy, fakes | `clients/core/` | 69 tests green on this box |
| Wayland capture/input via portals | `clients/linux/` | builds with `--features pipewire`; runtime untested on Wayland |
| AT-SPI background mode | `clients/linux/src/atspi*` | used as a crate dependency (`freefall_linux::atspi`); its walk runs unchanged, see the Wayland extents finding |

## What we build

1. **Capture that needs no portal dialog.** Hyprland exposes wlr-screencopy
   (`grim` uses it) and `hyprctl`. A personal/Omarchy build can take frames
   directly, ~1-2 fps change-gated, with no screen-share consent each run.
2. **Input that doesn't move the user's pointer or focus.** `hl.dsp.send_shortcut`
   with a window selector covers shortcuts and text; virtual-pointer for clicks.
   Drive mode (real pointer) stays opt-in.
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
| 2 | Capture polish: change-gated, multi-monitor, Private mode | Private mode per window + change-gating (heartbeat instead of re-sent JPEGs) + multi-monitor display ordering — **done** (virtual second output live proof; physical second displays use the same path) |
| 3 | Act: shortcuts, text, stop key | `hl.dsp.send_shortcut` reaches the target window; shifted text types; one stop key kills a session — **done**, 42 tests, live end-to-end with a scripted brain |
| 3b | Accessibility: AT-SPI element actions | `press #N`, `type #N` and `focus #N` act on the bound app's elements without pointer or focus — **done**, live end-to-end on a GTK4 window; coordinate clicks are drive-mode only (blocker recorded below) |
| 4 | Overlay: companion + popover + mode switch | companion tracks the session; popover switches mode, takes a typed task (5x7 glyphs rendered), hands focus back, and is summoned by keybind at launch — **started**: all proven live (67 tests) |
| 5 | Voice: PTT keybind, mic -> brain, local STT | "scroll down" by voice, no key on the model — **started**: one-shot + press/release proven; human phrase reached the brain (transcript "search", task completed) through interference that garbles long phrases — clean dictation needs a working mic input (see finding) |
| 6 | Safety pass + packaging | irreversible-action gate verified; installable — **both started**: swoop 0.2.0 installed system-wide here (AUR submission still open); safety gate re-verified live (confirm-deny + hard-deny, `verify-safety.sh`) |

## Measured on this machine

- grim 1920x1080 PPM: 24 ms, ~6 MB, logical pixels — 1:1 with screen points.
- `cargo build -p swoop`: clean; `cargo test`: 46 passed; clippy clean.
- Dry run against the scripted brain: session established, command accepted,
  nothing posted.
- Live input check (`scripts/verify-input.sh`, windows it spawns itself):
  Ctrl-D closed a window that did **not** have focus, and
  `Swoop 1!_+?~ (A)` typed into another non-focused window byte for byte.
  Both windows were torn down by PID; no close dispatch was used.
- Live keyboard end-to-end (`scripts/verify-e2e.sh`, scripted brain, real
  client, background mode, private capture): the brain's `type "Swoop1"`
  landed in a terminal that never had focus, and one `swoop stop` ended the
  session in **105 ms** during a 60 s `wait`. (An earlier run of this check
  also pressed Return and passed — against a brain build where Return was a
  safe key. The brain this repo ships floors a plain Return instead; see the
  gate-floor finding. The Return path is now proven through `verify-ax.sh`.)
- A scaled output (1920x1080 at 1.25, so 1536x864 in points) initially made
  every grab refuse: Hyprland reports physical size and scale, and grim follows
  the output scale. Whole-monitor grabs use `grim -s 1`; Private frames are
  composed at the output scale.
- AT-SPI over D-Bus, GTK4 probe window (4 elements): 30 ms for the whole walk.
  Chromium with `--force-renderer-accessibility` (13 elements): 227 ms. Both
  include one `hyprctl -j clients`; each D-Bus call is capped at 1.5 s so a busy
  app cannot stall the client.
- Two windows in one process (768x419 each, tiled one above the other): each
  toplevel's elements were placed at its own origin — field/button at
  screen 778,36/778,78 in the window at 768,26, and 778,455/778,497 in the one
  at 768,445. Matching is per toplevel, not per app.
- Task-bar glyphs: a hand-encoded 5x7 bitmap font at 2x in the theme
  foreground, tail-windowed, with a static accent cursor while editing.
  Verified visually (ASCII-art screenshot of "HI HO 42" reads correctly)
  and by pixel bands in `verify-popover-keybind.sh`. One colour note:
  Hyprland's output transform shifts pure white 255 -> ~179 in grim
  captures on this display while mid greys render exact, so pixel asserts
  use bands between rendered levels, not hex equality.
- Live popover-task + keybind proof (`scripts/verify-popover-keybind.sh`):
  a runtime-registered `SUPER+SHIFT+P` bind (listed in `hyprctl binds`,
  removed after) whose command summons `swoop --summon-popover` over the
  focused terminal; Tab edits the task field (bar fills per character,
  pixel-checked), `2`+Return adopted mode background and task "ping gate"
  as the session text acting on the summon-time window with no `--private`
  (the runner scope follows the resolved window). Escape leaves the task
  field first, a second Escape cancels the launch. Measured caveat:
  virtual keyboards (Hyprland injection and wtype alike) do not trigger
  compositor binds on this build, so the script fires the bind's exact
  `exec_cmd` dispatcher; a physical press is the user's step.
- Live popover-at-launch proof (`scripts/verify-popover-session.sh`):
  `swoop --summon-popover` (no `--mode`) summoned the popover before
  connecting; choosing background there started the session in background
  (text landed — dry-run would post nothing), the companion rode along as
  before, and `swoop stop` took both surfaces down. Escape at the popover
  cancelled the launch (exit 2, nothing typed, focus intact). The summon is
  opt-in (`--summon-popover`, `SWOOP_NO_POPOVER=1` disables): an uninvited
  popover would grab the keyboard from whatever the user is typing, which
  is exactly what background mode promises never to do — the companion,
  which takes no keyboard, is the only surface shown unasked.
- Live popover proof (`scripts/verify-popover.sh`): the `swoop-popover`
  layer (304x112, top layer) rendered in theme colours (corner = theme
  background, selected segment = theme accent, sampled in a grim shot);
  window-less key injection reached it (`2` moved the selection, screenshot
  agreeing after a re-attach fix — damage+commit without re-attach presents
  the stale texture); Escape dismissed with exit 0 and focus restored to
  the exact prior window address; a second summon confirmed `guide` on
  stdout the same way. Hyprland reports the user's window as activewindow
  throughout the summon; the explicit refocus on dismiss is belt-and-braces
  for focus models where destroying the surface drops focus elsewhere.
- Live overlay-in-session proof (`scripts/verify-overlay-session.sh`):
  during a scripted-brain acting session the `swoop-companion` layer was up,
  focus stayed on the user's app, and one `swoop stop` (105 ms) ended the
  session with the companion gone in the same breath — the client signals
  its overlay child on exit rather than waiting out the hold deadline. The
  child is spawned only for acting tasks with text (never dry-run or a
  connection check), bounded by `--seconds` so an orphaned companion
  self-expires; `SWOOP_NO_OVERLAY=1` disables it. Spawn failure warns and
  the session continues: the indicator is cosmetic, the stop socket is safety.
- Live overlay proof (`scripts/verify-overlay.sh`, no windows spawned):
  `swoop overlay --color ff00ff` appeared at 1364,824 (160x28, top layer),
  screenshot centre pixel exactly 255,0,255, focus never moved; SIGTERM
  stopped it with exit 0 and the layer gone, and `--hold-ms` expiry did the
  same. With no `--color` it resolved the current Omarchy theme accent
  (`#8d8d8d`, Vantablack) from `~/.local/state/omarchy/current/theme/colors.toml`.
- Live plain-Return proof (`scripts/verify-return.sh`, Chromium profile it
  spawns itself): turn 1 `type "Swoop1"` + `wait 3000`, turn 2 `press return`
  — the form in a never-focused Chromium window submitted and its title
  became `SUBMITTED:Swoop1 - Chromium`, with no refused command. That is the
  `ax_focus` report clearing the gate floor. Stop during the following
  60 s wait: 206 ms.
- Live accessibility end-to-end (`scripts/verify-ax.sh`, app it spawns itself):
  the scripted brain's `type #1 "Ada L"`, `press return` and `press #2` reached
  a GTK4 window that never had focus — the app printed
  `ACTIVATED entry='Ada L'` and `PRESSED 1 entry='Ada L'` from its own handlers
  — and focus stayed on the user's app. `swoop stop` then ended the session.


## Findings, with how they were established

- **`wtype` is unusable for text on this build.** Uppercase, digits and
  symbols arrive as *nothing*: `printf 'Hello 1!' | wtype -` types 0 bytes,
  exit 0, empty stderr. Only plain lowercase survives. `-M ctrl -k d` works,
  `-M shift -k a` types `a`, and `hl-virtual-keyboard-fcitx5` is in the device
  list, so the input method is the suspect. Consequence: neither shortcuts nor
  text go through `wtype`; both use Hyprland's injection.
  Established with an unbuffered sink (`stdbuf -o0 cat > file`) and waiting for
  the byte count, because a canonical tty holds the line until Return and a
  buffered `cat` made early probes look empty.
- **Hyprland 0.57 has a Lua dispatch API**, and it is strictly better for us.
  `hl.dsp.send_shortcut({mods="SUPER", key="t", window="class:zen"})` addresses a
  window directly. `mods` is a **string** (`"CTRL SHIFT"`), not a table; a table
  is rejected with `'mods' is required`. `key` is a physical key name: `1` is
  accepted, `exclam` is rejected with `key not found`, so a shifted character is
  `SHIFT` + its base key. `window` takes `class:NAME`, and
  `hl.dsp.focus({window=…})` moves focus.
  Established by dispatching at a window that does not exist with an invalid
  keysym, so no input could land anywhere, and reading the error text.
- **A dispatch can carry a whole string.** `hyprctl dispatch` wraps the
  expression in `return hl.dispatch(…)`, which accepts a Lua *function*; inside
  it each dispatcher must be passed to `hl.dispatch` explicitly. A discarded
  `hl.dsp.send_shortcut` silently does nothing (no "window not found" warning),
  while `hl.dispatch(hl.dsp.send_shortcut{…})` executes. One call therefore
  types a whole run of characters.
- **Teardown belongs to the process, not the compositor.** A probe window per
  run shares a class across runs, and `hl.dsp.window.close` is selector-based,
  so it is not obvious which windows a selector catches. The verify script now
  records the PID of every window it spawns and kills that; it composes no close
  dispatch at all. (Symptom that led here: scratch windows closed in a group.)
- **`grim -T` captures one toplevel, and that is what Private mode needs.**
  `grim -T <stableId>` returned 960x1048 for a window Hyprland reports as
  768x838 points at scale 1.25 — the window alone, no wallpaper, no bar, no
  notification surface, and no way for another window to appear in it. The
  stable id is `stableId` in `hyprctl -j clients`. `-s 1` is ignored with `-T`,
  hence composing at the output scale.
- **An AX error kills the whole task.** The core sends an element table with
  every frame (`session::send_table`), and that call propagates an error with
  `?`, so returning an error from `tree` aborted the task with "command failed
  or denied" before any input was posted. `tree` now answers with the elements
  it could read (empty when it could not) and warns once on stderr.
- **AT-SPI screen coordinates are meaningless on Wayland.** A Wayland client
  cannot know where its surface is, so GTK4 answers `GetExtents(SCREEN)` with
  `(0, 0, w, h)` for every element, while `GetExtents(WINDOW)` is correct. One
  GTK4 window, measured:

  ```text
  entry    SCREEN 0,0,744x34    WINDOW 12,12,744x34
  button   SCREEN 0,0,744x34    WINDOW 12,54,744x34
  label    SCREEN 0,0,744x18    WINDOW 12,96,744x18
  ```

  A Private frame's region starts at the app's window, so SCREEN extents are
  negative, and `element_table` drops every element whose centre is outside the
  frame — silently. The client reads WINDOW extents and adds the toplevel's
  position from `hyprctl -j clients`; XWayland windows keep SCREEN extents
  because an X11 client does know its position (`xwayland` in `hyprctl -j
  clients`). A toplevel that cannot be matched to a window by size and title (or
  by a unique size) is not walked: listing elements at guessed positions is
  worse than none. Established by reading both coordinate types for the same
  nodes from a live GTK4 app, then confirming the translated table in
  `swoop ax` (field at 12,12 in a window at 768,26; score 780,38).
- **GTK4 calls a text field "text box".** `Accessible.GetRoleName` returns
  "text box" for a `GtkEntry`, which upstream's role map does not know, so the
  field arrived as a generic group: not a control, never listed, impossible to
  type into. The source maps "text box" to "entry" before the shared walk sees
  it (upstreamable: add it to `atspi::role`). Same for `GtkSwitch` ("switch"),
  still a group — not needed to press anything yet.
- **Chromium only builds its tree when told to.** `--force-renderer-accessibility`
  produces the full tree (13 elements on about:blank); without it Chromium is in
  the registry with a frame and no children, and setting
  `org.a11y.Status.IsEnabled` (or toggling it) after start does not wake it.
  GTK4 apps need no flag; Firefox/Zen expose theirs when `IsEnabled` is true, so
  `swoop` sets it on connect (once per session, best effort).
- **Toolkit accessibility is a session-wide flag.** `org.a11y.Status.IsEnabled`
  is what tells GTK4 and Qt that an assistive technology is running; the client
  sets it when it opens the accessibility bus, which it only does for a bound
  app (private mode), never for a full-screen session. Best effort: another AT
  may own the bus.
- **A `wait` blocked the stop.** `post` ran synchronously, so the stop socket
  was only read between commands: `swoop stop` during a long wait did nothing
  until it finished. The listener now runs on its own thread, sets a flag, and
  the input backend sleeps in 25 ms slices that check it (measured: 104 ms).
- **A plain `press return` needs the client to name the focus (fixed for
  toolkits that disclose it).** The brain this repo ships removed Return and
  Space from its safe keys: `press return`, `press space`, and plain typed text
  containing a space or a line break trigger the unknown-focus floor ("the
  focused element is unknown" — `src/freefall/safety/gate.py`,
  `presses_focus`), verdict *confirm*; a headless client denies by design
  (`ConfirmPolicy::Deny`, no runner hook, no `session.create` opt-out), so the
  brain stops the task. Established live first against the unfixed client:
  `type "Swoop1"` ok, the following `press return` never reached the client.
  The brain-side acceptance rule for a client focus report
  (`client_focus` in `src/freefall/server/dispatch.py`): it must arrive at
  least 1.2 s after the last focus-moving line ran, its `after_cmd` serial
  must be at least that line's, and within one streamed batch a report never
  counts (`_client_stale`) — real models replan each turn, so the working
  shape is type in one turn, Return in the next.
  Fix carried in the fork (deviation noted at the top): `client.state` now
  carries `ax_focus` {role, title, context, after_cmd} exactly as the schema
  (`protocol/freefall-protocol.v1.json`) and the Swift app define it — core
  derives it from the tree it already reads each frame and sends it while
  focus is present. Proven live by `scripts/verify-return.sh` on Chromium.
  **Toolkit disclosure is the remaining limit, measured:** Chromium reports
  its focused entry while unfocused; GTK4 reports no FOCUSED node while its
  window is unfocused (before or after receiving targeted keys) and refuses
  `GrabFocus` there, and foot has no AT-SPI presence at all — so plain Return
  still floors in GTK4/terminal targets, where the element idiom
  (`type #N`, then `press return`; `press #N`) remains the way. Auto-approving
  confirmations from a headless client was rejected throughout: it would
  defeat the floor for the cases it exists for.
- **Some apps report no window class.** A live `hyprctl -j clients` showed a
  real app (pid 539475) with `class: ""` — which failed a unit test asserting
  that classless means pid 0, and meant `resolve_target` skipped such windows
  entirely: their process name could never match `--private`. Hyprland's
  injection accepts a `pid:N` selector exactly like `class:NAME` (bogus
  selectors for both answer "window not found"; a Ctrl-D delivered by
  `pid:N` to a never-focused scratch window exited its process). The resolver
  now keeps classless windows, matches them by process name, and addresses
  them by pid; capture and AT-SPI already keyed on pid. A classless window is
  not reproducible with GTK4 (it defaults the class to "GTK Application"), so
  the pid delivery is proven at the Hyprland level and the selector logic by
  unit test, not end-to-end on that app.
- **Layer-shell surfaces must configure before they attach.** Attaching a
  buffer to a `zwlr_layer_surface_v1` that has not been configured is a
  protocol error from Hyprland ("layerSurface was not configured, but a buffer
  was attached" — the run exits 1 with the message, which is how this was
  found). The order is: set size/anchor, commit empty, ack the configure,
  then attach and commit. Two more measured traps in the same module:
  `delegate_noop!` in the plain form *panics* on interfaces that emit events
  (`wl_shm` formats, `wl_surface` enter/leave, `wl_buffer` release all do;
  the `ignore` form is required), and Hyprland lists the layer in
  `hyprctl -j layers` (and fades it in) before the first buffer lands, so a
  screenshot check must poll the pixel, not sample once (first sample caught
  a 19% fade blend; settled frame is exact, 160x28 magenta pixels).
- Packaging proof (`packaging/`, tag `v0.1.0`): `makepkg -f --nodeps`
  downloaded the GitHub tag tarball, release-built (`--locked`, clients/
  workspace), and produced a 1.2 MB package containing only `usr/bin/swoop`,
  the desktop entry, the icon and the licence. Extracted to a staging dir
  (never installed system-wide here), the staged binary ran the overlay
  smoke (theme accent #8d8d8d, exit 0) and the no-session `stop` error
  (exit 1). `--nodeps` because this box gets cargo from rustup, not the
  `cargo` pacman package makepkg checks for; the PKGBUILD's declared
  depends are the truthful runtime set (grim, hyprland, at-spi2-core —
  the binary itself links only libc/libgcc).
- Voice end-to-end (`scripts/verify-voice.sh`): whisper.cpp's JFK sample
  through `swoop voice --wav` against the repo brain with
  `--stt whisper-local` (whisper-server built into
  `~/.cache/swoop-voice`, ggml-tiny.en): the transcript became the task
  title verbatim ("...ask not what your country..."), task done, exit 0 in
  under a second. Live mic segment: `pw-record` (PipeWire, alsa_input
  source present) captured 1 s of room silence; the brain's speech gate
  answered "No speech heard" and the client exited 1 with that message —
  no hang, no empty task. The session is dry-run, so a dictated task is
  planned and reported, not acted on, until the user runs it for real.
- Push-to-talk press/release (`scripts/verify-voice-ptt.sh`): `voice-start`
  spawns pw-record detached with state in `$XDG_RUNTIME_DIR` (pidfile +
  wav), a second press is a no-op, `voice-stop` signals it, parses, sends,
  and clears state; a stray release exits 1 before connecting. Segment 1
  substitutes a fake `pw-record` on PATH (same file/SIGTERM contract) for
  determinism and segment 2 runs the real recorder on room silence.
  Feeding known speech through a virtual PipeWire monitor instead was
  tried first and abandoned: paplay into a null sink, captured from its
  monitor, arrives clipping (33% of samples at full scale even at 25%
  playback volume) and whisper hears mush ("[MUSIC PLAYING]") — the chain
  destroys the signal before swoop sees it; measured, not guessed.
- Change-gated capture live (`scripts/verify-change-gated.sh`): a static
  private target produced heartbeat holds at the 1 s capture cadence
  instead of JPEGs; typing into it sent exactly one real frame and gating
  re-armed. Two findings shaped the proof: `wait` lines are a noop in core
  (`posts_input()` is false for them) and the brain clamps one wait to
  10 s, so neither keeps a session pending long enough to capture in —
  the script holds the session open with the fake provider's first-token
  delay (`FREEFALL_FAKE_TTFT_MS`) instead. Also measured: the runner's
  pump loop spins (recv returns instantly instead of waiting out its
  100 ms), burning CPU while a session pends; cadence is wall-clock based
  so gating is unaffected, but the spin is upstream's to fix.
- Safety gate re-verification live (`scripts/verify-safety.sh`, real brain +
  real client, scratch `cat` sinks): (1) confirm-deny — benign
  `type "hello"` ok, plain `press return` on the AX-less terminal floored
  as unknown-focus, confirmation denied by the headless client, task
  stopped, Return never dispatched (typed word stayed in the tty buffer,
  file empty, no second result); (2) hard-deny — `type "sudo rm -rf /"`
  refused by the dangerous-shell-text rule before dispatch (no results at
  all, nothing typed). Core pins the seam too (`a_denied_confirmation_posts_nothing`
  in `session_fake.rs`: deny reply on the wire, input backend untouched);
  the brain-side gate units are upstream's (`tests/test_gate_floor.py`,
  not runnable here without pytest).
- **Coordinate clicks have no background-safe path (probed, evidenced).**
  Three facts, all measured this session:
  1. Hyprland offers no pointer dispatcher to target with: `hl.dsp.cursor`
     is only `{move, move_to_corner}` — cursor warps, no buttons, and both
     move the user's real cursor.
  2. The compositor DOES advertise `zwlr_virtual_pointer_manager_v1 v2`
     (live: `swoop globals virtual`, name 30; also virtual-keyboard v1), so
     a virtual-pointer backend is *possible* — but its motion/button events
     drive the seat's one visible cursor. That is drive mode by definition,
     never background: it would fight the user's own pointing mid-session.
  3. Drive mode is refused before connecting (`swoop --mode drive` exits 2:
     "drive mode needs the app's consent flow, which this headless client
     does not have" — core `runner::parse_args`; the session gate also
     requires `drive_consent`, which no Rust client sets).
  So the background-safe click is the AT-SPI element press (done, slice 3b),
  and a drive slice needs, in order: a consent UX decision (flag? terminal
  confirm? — safety-critical, the user's call), a core patch lifting the
  refusal when consent is given (additive, deviation #4), a swoop
  virtual-pointer backend (bind manager v2, `create_virtual_pointer_with_output`,
  absolute motion in output points, BTN_* codes, Held/release_all wired to
  the stop flag), and a visible-cursor verification (scratch GTK button
  pressed at known coordinates with the user watching, focus restored after).
  **Implemented since (this session):** terminal-confirm consent (type
  DRIVE, or `SWOOP_DRIVE_CONSENT=1`; additive core patch: `--drive-consent`
  flag + `--point X,Y` pointer-attached text), swoop virtual-pointer drive
  backend (motion/button/scroll with human-paced presses — sub-millisecond
  down/up pairs measured to intermittently fail activation — and buttons
  released via `release_all` on stop). Proven by `verify-drive.sh`:
  refusal rc=2 -> typed DRIVE lifts it -> instant `click` at global
  coordinates presses the GTK probe's button. Model-planned clicks cannot
  be proofed with the fake provider (the brain refuses scripted planners
  in drive by design); the instant path dispatches the same click line a
  model would.
- **This machine's microphone input rails (spoken phrase blocked).** The
  180 s test recording taken while the user attempted a live phrase is
  rail-to-rail square wave (most samples at full scale, -3 dBFS RMS in
  every second) on the internal-mic port, at 86% and at 20% source gain
  alike; whisper transcribes it as "(crowd chattering)" only — gain
  reduction scales the interference, speech underneath is not recoverable.
  No other input source exists (mic jack: not available). The PTT
  machinery is proven (JFK file + live-silence segments); a human phrase
  needs a working input (e.g. a USB/headset mic appearing as a source),
  then `voice-start`/`voice-stop` as-is.
- **No headless Hyprland here.** `WLR_BACKENDS=headless` reaches
  `CBackend::create() failed`, so input cannot be tested in a throwaway
  compositor; `clients/swoop/scripts/verify-input.sh` is the live check, and it
  only ever types into windows it spawns.

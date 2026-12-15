//! The overlay companion: a layer-shell surface that shows Swoop is present
//! without ever taking focus or keyboard.
//!
//! Slice 4 starts here, with the smallest provable surface: a small solid
//! indicator anchored bottom-right on the top layer. It requests no keyboard
//! (`KeyboardInteractivity::None`), so Hyprland never focuses it and keys
//! keep going where the user is working; it draws in the current Omarchy
//! theme's accent colour. `swoop overlay [--color HEX] [--hold-ms N]` shows
//! it until the hold expires or SIGTERM/SIGINT arrives, then destroys the
//! surface and exits — the compositor drops the layer either way, but an
//! explicit destroy keeps the stop deliberate.
//!
//! The popover (`swoop popover`, below) is the keyboard-interactive half:
//! summoned explicitly, it takes the keyboard to switch mode (1/2/3, arrows,
//! Enter to confirm, Esc to dismiss) and gives focus back to the window that
//! had it on every exit path. Anchoring the companion at the action site and
//! a task field in the popover are still to come.

use std::env;
use std::fs::OpenOptions;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use memmap2::MmapMut;
use rustix::event::{PollFlags, PollFd};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_keyboard, wl_registry, wl_seat, wl_shm, wl_shm_pool,
    wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1, zwlr_layer_surface_v1,
};

/// Layer namespace Hyprland lists this surface under (`hyprctl -j layers`).
pub const NAMESPACE: &str = "swoop-companion";
pub const WIDTH: i32 = 160;
pub const HEIGHT: i32 = 28;
/// No theme found: a plain visible blue. The theme accent wins when present.
pub const DEFAULT_COLOR: [u8; 3] = [0x7a, 0xa2, 0xf7];

/// Popover (slice 4): a keyboard-interactive surface for mode switching.
/// Summoned explicitly, it takes the keyboard while up and gives focus back
/// to the window that had it when dismissed — net focus never changes.
pub const POPOVER_NAMESPACE: &str = "swoop-popover";
pub const POP_W: i32 = 304;
pub const POP_H: i32 = 132;
/// Segment geometry inside the popover; the verify script samples these.
pub const SEG_X0: i32 = 8;
pub const SEG_Y: i32 = 34;
pub const SEG_W: i32 = 88;
pub const SEG_H: i32 = 64;
pub const SEG_GAP: i32 = 8;
/// Task bar geometry: a track under the segments whose filled width grows
/// six points per typed character (glyphs are later polish; the bar is what
/// the verify script samples).
pub const TASK_X0: i32 = 8;
pub const TASK_Y: i32 = 106;
pub const TASK_H: i32 = 16;
pub const TASK_CHAR_W: i32 = 12;
/// Glyph scale for the task bar (a 5x7 font at 2x = 10x14 px per char).
pub const GLYPH_SCALE: i32 = 2;
/// Fallback task-text colour when the theme names no foreground.
pub const DEFAULT_FG: [u8; 3] = [0xcd, 0xd6, 0xf4];
pub const TASK_MAX_CHARS: usize = 120;
pub const DEFAULT_BG: [u8; 3] = [0x1e, 0x1e, 0x2e];
pub const DEFAULT_MUTED: [u8; 3] = [0x45, 0x47, 0x5a];
/// Modes the popover switches between, in segment order (keys 1/2/3).
pub const MODES: [&str; 3] = ["dry-run", "background", "guide"];

/// How a popover run ended: a confirmed mode, or any dismissal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopoverOutcome {
    /// Enter confirmed: mode index into MODES plus the typed task ("" when
    /// the task field was left empty).
    Selected { index: usize, task: String },
    Dismissed,
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_sig: i32) {
    STOP.store(true, Ordering::SeqCst);
}

unsafe extern "C" {
    fn signal(signum: i32, handler: *const ()) -> *const ();
    fn kill(pid: i32, sig: i32) -> i32;
}

/// SIGTERM a process we spawned (the session's companion child). The
/// overlay treats it as a clean stop: destroy the surface, exit 0.
pub fn terminate(pid: u32) {
    // SAFETY: a plain kill(2) to a pid this process spawned; the result is
    // ignored (already-dead is fine, the caller reaps with try_wait).
    unsafe {
        kill(pid as i32, 15);
    }
}

fn install_signals() {
    // SAFETY: the handler only sets an atomic flag, which is signal-safe;
    // the poll loop recomputes its deadline every iteration, so whether or
    // not poll restarts after a signal, the flag is seen promptly.
    unsafe {
        signal(2, on_signal as *const ()); // SIGINT
        signal(15, on_signal as *const ()); // SIGTERM
    }
}

/// `#rrggbb` or `rrggbb` to RGB bytes.
pub fn parse_hex_color(s: &str) -> Option<[u8; 3]> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(s, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

fn argb(c: [u8; 3]) -> [u8; 4] {
    [c[2], c[1], c[0], 0xff]
}

/// One colour out of an Omarchy `colors.toml`, line-scanned (the file is
/// generated key/value pairs; a TOML parser for one key is not worth a
/// dependency). `accent_foreground` does not count as `accent`: the byte
/// after the key must be the `=` of its own assignment.
pub fn color_from_toml(text: &str, key: &str) -> Option<[u8; 3]> {
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix(key) else {
            continue;
        };
        let Some(value) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        if let Some(c) = parse_hex_color(value.trim().trim_matches('"')) {
            return Some(c);
        }
    }
    None
}

/// The `accent` colour: see `color_from_toml`.
pub fn accent_from_toml(text: &str) -> Option<[u8; 3]> {
    color_from_toml(text, "accent")
}

/// One colour from the current Omarchy theme, from wherever this install
/// keeps the generated current theme (state dir first, then config dir).
pub fn theme_color(key: &str) -> Option<[u8; 3]> {
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Ok(x) = env::var("XDG_STATE_HOME") {
        paths.push(PathBuf::from(x).join("omarchy/current/theme/colors.toml"));
    }
    if let Ok(h) = env::var("HOME") {
        let h = PathBuf::from(h);
        paths.push(h.join(".local/state/omarchy/current/theme/colors.toml"));
        paths.push(h.join(".config/omarchy/current/theme/colors.toml"));
    }
    if let Ok(x) = env::var("XDG_CONFIG_HOME") {
        paths.push(PathBuf::from(x).join("omarchy/current/theme/colors.toml"));
    }
    for p in paths {
        if let Ok(text) = std::fs::read_to_string(&p) {
            if let Some(c) = color_from_toml(&text, key) {
                return Some(c);
            }
        }
    }
    None
}

/// The current Omarchy theme's accent colour.
pub fn theme_accent() -> Option<[u8; 3]> {
    theme_color("accent")
}

/// Colour resolution: `--color`, then `$SWOOP_OVERLAY_COLOR`, then the
/// Omarchy theme accent, then the built-in default.
pub fn resolve_color(arg: Option<&str>) -> Result<[u8; 3], String> {
    if let Some(s) = arg {
        return parse_hex_color(s)
            .ok_or_else(|| format!("not a colour: {s:?} (want #rrggbb)"));
    }
    if let Ok(s) = env::var("SWOOP_OVERLAY_COLOR") {
        if let Some(c) = parse_hex_color(&s) {
            return Ok(c);
        }
    }
    Ok(theme_accent().unwrap_or(DEFAULT_COLOR))
}

#[derive(Default)]
struct State {
    globals: Vec<(u32, String, u32)>,
    configured: bool,
    closed: bool,
    _pool: Option<wl_shm_pool::WlShmPool>,
    /// The shm file's fd, kept open for the run: the pool request borrows it
    /// at call time and the fd must outlive the flush that sends it.
    _shm_fd: Option<std::os::fd::OwnedFd>,
    _buffer: Option<wl_buffer::WlBuffer>,
    // Popover: keyboard seat bound, current selection, pending redraw.
    seat_keyboard: bool,
    selected: usize,
    dirty: bool,
    outcome: Option<PopoverOutcome>,
    pop_surface: Option<wl_surface::WlSurface>,
    /// Typed task text and whether the task field is being edited (Tab
    /// toggles; in edit mode printable keys type instead of navigating).
    task: String,
    editing: bool,
    shift: bool,
    popover_file: Option<std::fs::File>,
    pop_colors: PopoverColors,
}

impl State {
    fn select(&mut self, i: usize) {
        if i != self.selected {
            self.selected = i;
            self.dirty = true;
            eprintln!("popover: mode={}", MODES[i]);
        }
    }

    /// One key press by evdev code (the `key` in wl_keyboard.key).
    /// Navigation mode: arrows/1/2/3 choose, Enter confirms, Esc dismisses.
    /// Edit mode (Tab toggles): printable keys type into the task,
    /// Backspace deletes, Esc leaves edit mode, Enter confirms.
    fn on_key(&mut self, key: u32) {
        const KEY_ESC: u32 = 1;
        const KEY_BACKSPACE: u32 = 14;
        const KEY_TAB: u32 = 15;
        const KEY_1: u32 = 2;
        const KEY_2: u32 = 3;
        const KEY_3: u32 = 4;
        const KEY_ENTER: u32 = 28;
        const KEY_KPENTER: u32 = 96;
        const KEY_LEFT: u32 = 105;
        const KEY_RIGHT: u32 = 106;
        const KEY_UP: u32 = 103;
        const KEY_DOWN: u32 = 108;
        match key {
            KEY_ESC if self.editing => {
                self.editing = false;
                self.dirty = true;
            }
            KEY_ESC => self.outcome = Some(PopoverOutcome::Dismissed),
            KEY_ENTER | KEY_KPENTER => {
                self.outcome = Some(PopoverOutcome::Selected {
                    index: self.selected,
                    task: self.task.clone(),
                })
            }
            KEY_TAB => {
                self.editing = !self.editing;
                self.dirty = true;
            }
            KEY_BACKSPACE if self.editing => {
                self.task.pop();
                self.dirty = true;
            }
            KEY_LEFT | KEY_UP if !self.editing => {
                self.select((self.selected + MODES.len() - 1) % MODES.len())
            }
            KEY_RIGHT | KEY_DOWN if !self.editing => self.select((self.selected + 1) % MODES.len()),
            _ if self.editing => {
                if let Some(c) = evdev_char(key, self.shift) {
                    if self.task.chars().count() < TASK_MAX_CHARS {
                        self.task.push(c);
                        self.dirty = true;
                    }
                }
            }
            KEY_1 => self.select(0),
            KEY_2 => self.select(1),
            KEY_3 => self.select(2),
            _ => {}
        }
    }
}

/// Physical key (evdev code) to the character it types on a US layout,
/// honouring Shift. The compositor reports physical codes, so this is a
/// layout choice, documented as such; arrows/enter/esc never reach here.
fn evdev_char(key: u32, shift: bool) -> Option<char> {
    let c = match key {
        16 => 'q', 17 => 'w', 18 => 'e', 19 => 'r', 20 => 't', 21 => 'y', 22 => 'u',
        23 => 'i', 24 => 'o', 25 => 'p',
        30 => 'a', 31 => 's', 32 => 'd', 33 => 'f', 34 => 'g', 35 => 'h', 36 => 'j',
        37 => 'k', 38 => 'l',
        44 => 'z', 45 => 'x', 46 => 'c', 47 => 'v', 48 => 'b', 49 => 'n', 50 => 'm',
        2 => '1', 3 => '2', 4 => '3', 5 => '4', 6 => '5', 7 => '6', 8 => '7', 9 => '8',
        10 => '9', 11 => '0', 57 => ' ', 12 => '-', 13 => '=', 26 => '[', 27 => ']',
        39 => ';', 40 => '\'', 41 => '`', 43 => '\\', 51 => ',', 52 => '.', 53 => '/',
        _ => return None,
    };
    if !shift {
        return Some(c);
    }
    Some(match c {
        '1' => '!', '2' => '@', '3' => '#', '4' => '$', '5' => '%', '6' => '^',
        '7' => '&', '8' => '*', '9' => '(', '0' => ')', '-' => '_', '=' => '+',
        '[' => '{', ']' => '}', ';' => ':', '\'' => '"', '`' => '~', '\\' => '|',
        ',' => '<', '.' => '>', '/' => '?',
        other => other.to_ascii_uppercase(),
    })
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        // Bind the keyboard once the seat advertises one. The popover is
        // keyboard-interactive (Exclusive), so the compositor focuses this
        // surface's keyboard while it is up.
        if let wl_seat::Event::Capabilities { capabilities: caps } = event {
            let keyboard = matches!(caps, wayland_client::WEnum::Value(c) if c.contains(wl_seat::Capability::Keyboard));
            if keyboard && !state.seat_keyboard {
                state.seat_keyboard = true;
                seat.get_keyboard(qh, ());
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Key { key, state: pressed, .. } => {
                if matches!(pressed, wayland_client::WEnum::Value(wl_keyboard::KeyState::Pressed)) {
                    state.on_key(key);
                }
            }
            wl_keyboard::Event::Modifiers { mods_depressed, .. } => {
                // xkb modifier mask: bit 0 is Shift.
                state.shift = mods_depressed & 1 != 0;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.push((name, interface, version));
        }
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        surface: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                state.configured = true;
                surface.ack_configure(serial);
            }
            zwlr_layer_surface_v1::Event::Closed => {
                state.closed = true;
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(State: wl_compositor::WlCompositor);
wayland_client::delegate_noop!(State: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(State: wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(State: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(State: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(State: zwlr_layer_shell_v1::ZwlrLayerShellV1);

fn wait_readable(conn: &Connection, timeout: Duration) -> Result<bool, String> {
    let fd = conn.as_fd();
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    let ts = rustix::time::Timespec {
        tv_sec: timeout.as_secs().min(i64::MAX as u64) as i64,
        tv_nsec: timeout.subsec_nanos() as i64,
    };
    match rustix::event::poll(&mut fds, Some(&ts)) {
        Ok(0) => Ok(false),
        Ok(_) => Ok(fds[0].revents().intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP)),
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Ok(false),
        Err(e) => Err(format!("poll on the Wayland socket: {e}")),
    }
}

fn bind<T>(
    state: &State,
    registry: &wl_registry::WlRegistry,
    qh: &QueueHandle<State>,
    interface: &str,
    max_version: u32,
) -> Result<T, String>
where
    T: wayland_client::Proxy + 'static,
    State: Dispatch<T, ()>,
{
    let (name, _, version) = state
        .globals
        .iter()
        .find(|(_, iface, _)| iface == interface)
        .ok_or_else(|| format!("the compositor does not offer {interface} (wlr-layer-shell needs Hyprland)"))?;
    Ok(registry.bind::<T, (), State>(*name, (*version).min(max_version), qh, ()))
}

/// Pump Wayland events until `done` holds, the surface closes, a stop
/// signal lands, or `deadline` passes. Returns whether `done` was reached
/// (false on deadline/close/stop without it).
fn pump_until<F>(
    queue: &mut wayland_client::EventQueue<State>,
    conn: &Connection,
    state: &mut State,
    deadline: Option<Instant>,
    mut done: F,
) -> Result<bool, String>
where
    F: FnMut(&State) -> bool,
{
    loop {
        queue
            .dispatch_pending(state)
            .map_err(|e| format!("Wayland dispatch: {e:?}"))?;
        conn.flush()
            .map_err(|e| format!("cannot flush the Wayland connection: {e:?}"))?;
        if done(state) {
            return Ok(true);
        }
        if state.closed || STOP.load(Ordering::SeqCst) {
            return Ok(false);
        }
        let remaining = match deadline {
            Some(d) => {
                let left = d.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Ok(false);
                }
                left
            }
            None => Duration::from_millis(250),
        };
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let slice = remaining.min(Duration::from_millis(250));
        match wait_readable(conn, slice) {
            Ok(true) => match guard.read() {
                Ok(_) => {}
                Err(e) => {
                    // A spurious wakeup (nothing to read after all) is not
                    // an error; anything else is. The io error sits in the
                    // source chain under the (opaque) WaylandError.
                    let mut src: Option<&(dyn std::error::Error + 'static)> = Some(&e);
                    let mut would_block = false;
                    while let Some(err) = src {
                        if let Some(io) = err.downcast_ref::<std::io::Error>() {
                            would_block = io.kind() == std::io::ErrorKind::WouldBlock;
                            break;
                        }
                        src = err.source();
                    }
                    if !would_block {
                        return Err(format!("reading Wayland events: {e:?}"));
                    }
                }
            },
            Ok(false) => {}
            Err(e) => return Err(e),
        }
    }
}

/// Show the companion until `hold` expires (forever when `None`) or a stop
/// signal arrives. Destroys the surface and flushes before returning.
/// Every global the compositor advertises, `(name, interface, version)`.
/// The drive-mode prerequisite probe (`swoop globals virtual`) rides on
/// this: whether `zwlr_virtual_pointer_manager_v1` is offered decides if a
/// virtual-pointer backend is even possible here.
pub fn list_globals() -> Result<Vec<(u32, String, u32)>, String> {
    let conn = Connection::connect_to_env()
        .map_err(|e| format!("cannot connect to the Wayland compositor ({e}): run inside Hyprland"))?;
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let mut state = State::default();
    let display = conn.display();
    let _registry = display.get_registry(&qh, ());
    queue
        .roundtrip(&mut state)
        .map_err(|e| format!("Wayland registry roundtrip: {e:?}"))?;
    let mut globals = state.globals;
    globals.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(globals)
}

/// `swoop globals [SUBSTR]`: list compositor globals, optionally filtered.
pub fn main_globals(args: &[String]) -> i32 {
    let filter: Option<&str> = match args {
        [] => None,
        [one] if !one.starts_with('-') => Some(one.as_str()),
        [flag, ..] if flag == "--help" || flag == "-h" => {
            eprintln!("usage: swoop globals [SUBSTR]");
            return 2;
        }
        [other, ..] => {
            eprintln!("unknown argument {other}\nusage: swoop globals [SUBSTR]");
            return 2;
        }
    };
    match list_globals() {
        Ok(globals) => {
            for (name, iface, version) in globals.iter().filter(|(_, i, _)| {
                filter.is_none_or(|f| i.contains(f))
            }) {
                println!("{name}\t{iface} v{version}");
            }
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

pub fn run(color: [u8; 3], hold: Option<Duration>) -> Result<(), String> {
    install_signals();
    let conn = Connection::connect_to_env()
        .map_err(|e| format!("cannot connect to the Wayland compositor ({e}): run inside Hyprland"))?;
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let mut state = State::default();
    let display = conn.display();
    let registry = display.get_registry(&qh, ());
    queue
        .roundtrip(&mut state)
        .map_err(|e| format!("Wayland registry roundtrip: {e:?}"))?;

    let compositor: wl_compositor::WlCompositor = bind(&state, &registry, &qh, "wl_compositor", 6)?;
    let shm: wl_shm::WlShm = bind(&state, &registry, &qh, "wl_shm", 1)?;
    let layer_shell: zwlr_layer_shell_v1::ZwlrLayerShellV1 =
        bind(&state, &registry, &qh, "zwlr_layer_shell_v1", 4)?;

    let surface = compositor.create_surface(&qh, ());
    let layer = layer_shell.get_layer_surface(
        &surface,
        None,
        zwlr_layer_shell_v1::Layer::Top,
        NAMESPACE.to_string(),
        &qh,
        (),
    );
    layer.set_anchor(
        zwlr_layer_surface_v1::Anchor::Bottom | zwlr_layer_surface_v1::Anchor::Right,
    );
    layer.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
    layer.set_exclusive_zone(0);
    layer.set_margin(0, 12, 12, 0);
    layer.set_size(WIDTH as u32, HEIGHT as u32);

    // One solid-colour shm buffer behind a /dev/shm file (tmpfs), unlinked
    // as soon as the pool holds the fd.
    let stride = WIDTH * 4;
    let size = stride * HEIGHT;
    let path = format!("/dev/shm/swoop-overlay-{}", std::process::id());
    let _ = std::fs::remove_file(&path);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| format!("cannot create the overlay's shm file at {path}: {e}"))?;
    file.set_len(size as u64)
        .map_err(|e| format!("cannot size the overlay's shm file: {e}"))?;
    {
        let mut mmap = unsafe { MmapMut::map_mut(&file) }
            .map_err(|e| format!("cannot mmap the overlay's shm file: {e}"))?;
        let px = argb(color);
        for chunk in mmap.chunks_exact_mut(4) {
            chunk.copy_from_slice(&px);
        }
    }
    let fd = file
        .as_fd()
        .try_clone_to_owned()
        .map_err(|e| format!("cannot clone the shm fd: {e}"))?;
    let pool = shm.create_pool(fd.as_fd(), size, &qh, ());
    state._shm_fd = Some(fd);
    let _ = std::fs::remove_file(&path);
    let buffer = pool.create_buffer(
        0,
        WIDTH,
        HEIGHT,
        stride,
        wl_shm::Format::Argb8888,
        &qh,
        (),
    );
    state._pool = Some(pool);
    state._buffer = Some(buffer.clone());

    // Layer-shell order: commit the empty surface first, wait for the
    // compositor's configure (acked in the Dispatch impl), and only then
    // attach a buffer — attaching earlier is a protocol error.
    surface.commit();
    let deadline = hold.map(|h| Instant::now() + h);
    let configured_deadline = Instant::now() + Duration::from_secs(5);
    let configured = pump_until(
        &mut queue,
        &conn,
        &mut state,
        Some(configured_deadline),
        |s| s.configured,
    )?;
    if !configured {
        if STOP.load(Ordering::SeqCst) || state.closed {
            layer.destroy();
            surface.destroy();
            let _ = conn.flush();
            return Ok(());
        }
        return Err("the compositor never configured the layer surface".into());
    }

    surface.attach(Some(&buffer), 0, 0);
    surface.damage(0, 0, WIDTH, HEIGHT);
    surface.commit();
    conn.flush()
        .map_err(|e| format!("cannot flush the Wayland connection: {e:?}"))?;
    eprintln!(
        "overlay: {NAMESPACE} {}x{} #{:02x}{:02x}{:02x} (no keyboard, no focus)",
        WIDTH,
        HEIGHT,
        color[0],
        color[1],
        color[2]
    );

    pump_until(&mut queue, &conn, &mut state, deadline, |_| false)?;

    layer.destroy();
    surface.destroy();
    let _ = conn.flush();
    Ok(())
}

fn fill_rect(px: &mut [u8], x: i32, y: i32, w: i32, h: i32, color: [u8; 3]) {
    let argb = argb(color);
    for yy in y..y + h {
        for xx in x..x + w {
            if xx < 0 || yy < 0 || xx >= POP_W || yy >= POP_H {
                continue;
            }
            let i = (yy * POP_W + xx) as usize * 4;
            px[i..i + 4].copy_from_slice(&argb);
        }
    }
}

/// The popover's one frame: background, an accent title strip, and one
/// segment per mode with the selected one in accent and the rest muted.
/// Segment geometry is the SEG_* constants (the verify script samples them).
/// A 5x7 bitmap font, rows top-to-bottom, bit 4 = leftmost column.
/// Letters render uppercase (the stored task keeps its case); unknown
/// characters fall back to `?` rather than a blank, so nothing is silently
/// dropped from view.
fn glyph(c: char) -> [u8; 7] {
    match c.to_ascii_uppercase() {
        'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111],
        'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        'J' => [0b00111, 0b00001, 0b00001, 0b00001, 0b00001, 0b10001, 0b01110],
        'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
        'X' => [0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b01010, 0b10001],
        'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111],
        '3' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00001, 0b10001, 0b01110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b01110, 0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001, 0b01110],
        '!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100],
        '@' => [0b01110, 0b10001, 0b10111, 0b10101, 0b10110, 0b10000, 0b01110],
        '#' => [0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010],
        '$' => [0b00100, 0b01111, 0b10100, 0b01110, 0b00101, 0b11110, 0b00100],
        '%' => [0b11001, 0b11010, 0b00010, 0b00100, 0b01000, 0b01011, 0b10011],
        '^' => [0b00100, 0b01010, 0b10001, 0b00000, 0b00000, 0b00000, 0b00000],
        '&' => [0b01100, 0b10010, 0b10100, 0b01000, 0b10101, 0b10010, 0b01101],
        '*' => [0b00100, 0b10101, 0b01110, 0b11111, 0b01110, 0b10101, 0b00100],
        '(' => [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010],
        ')' => [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000],
        '-' => [0b00000, 0b00000, 0b00000, 0b01110, 0b00000, 0b00000, 0b00000],
        '_' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111],
        '=' => [0b00000, 0b00000, 0b11111, 0b00000, 0b11111, 0b00000, 0b00000],
        '+' => [0b00000, 0b00100, 0b00100, 0b01110, 0b00100, 0b00100, 0b00000],
        '[' => [0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110],
        ']' => [0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110],
        '{' => [0b00110, 0b01000, 0b01000, 0b11100, 0b01000, 0b01000, 0b00110],
        '}' => [0b01100, 0b00010, 0b00010, 0b00111, 0b00010, 0b00010, 0b01100],
        '|' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        ';' => [0b00000, 0b00100, 0b00000, 0b00000, 0b01100, 0b01100, 0b00100],
        ':' => [0b00000, 0b00100, 0b00000, 0b00000, 0b00000, 0b00100, 0b00000],
        '\'' => [0b00100, 0b00100, 0b01000, 0b00000, 0b00000, 0b00000, 0b00000],
        '"' => [0b01010, 0b01010, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000],
        ',' => [0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100, 0b00100],
        '.' => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100],
        '/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        '<' => [0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010],
        '>' => [0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000],
        '?' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00100, 0b00000, 0b00100],
        '`' => [0b01000, 0b01000, 0b00100, 0b00000, 0b00000, 0b00000, 0b00000],
        '~' => [0b00000, 0b00000, 0b01001, 0b10110, 0b00000, 0b00000, 0b00000],
        '\\' => [0b10000, 0b10000, 0b01000, 0b00100, 0b00010, 0b00010, 0b00001],
        _ => [0b01110, 0b10001, 0b00001, 0b00110, 0b00100, 0b00000, 0b00100],
    }
}

fn draw_glyph(px: &mut [u8], rows: [u8; 7], x0: i32, y0: i32, color: [u8; 3]) {
    for (row, bits) in rows.iter().enumerate() {
        for col in 0..5 {
            if bits & (1 << (4 - col)) != 0 {
                fill_rect(
                    px,
                    x0 + col * GLYPH_SCALE,
                    y0 + row as i32 * GLYPH_SCALE,
                    GLYPH_SCALE,
                    GLYPH_SCALE,
                    color,
                );
            }
        }
    }
}

/// The popover's theme colours, resolved once at summon.
#[derive(Debug, Clone, Copy, Default)]
struct PopoverColors {
    bg: [u8; 3],
    accent: [u8; 3],
    muted: [u8; 3],
    fg: [u8; 3],
}

fn draw_popover(
    px: &mut [u8],
    selected: usize,
    task: &str,
    editing: bool,
    colors: PopoverColors,
) {
    let PopoverColors { bg, accent, muted, fg } = colors;
    fill_rect(px, 0, 0, POP_W, POP_H, bg);
    fill_rect(px, SEG_X0, 8, POP_W - 2 * SEG_X0, 10, accent);
    for i in 0..MODES.len() {
        let x = SEG_X0 + i as i32 * (SEG_W + SEG_GAP);
        fill_rect(px, x, SEG_Y, SEG_W, SEG_H, if i == selected { accent } else { muted });
    }
    // Task bar: muted track with the task's glyphs in the theme foreground;
    // the visible window is the tail (newest text, where the cursor is).
    // While editing, an accent block sits after the last character.
    let track_w = POP_W - 2 * TASK_X0;
    fill_rect(px, TASK_X0, TASK_Y, track_w, TASK_H, muted);
    let chars: Vec<char> = task.chars().collect();
    let visible = (track_w / TASK_CHAR_W) as usize;
    let start = chars.len().saturating_sub(visible);
    for (i, ch) in chars[start..].iter().enumerate() {
        let x = TASK_X0 + i as i32 * TASK_CHAR_W;
        draw_glyph(px, glyph(*ch), x, TASK_Y + 1, fg);
    }
    if editing {
        let cx = TASK_X0 + (chars.len() - start) as i32 * TASK_CHAR_W;
        if cx + 5 * GLYPH_SCALE <= TASK_X0 + track_w {
            fill_rect(px, cx, TASK_Y + 1, 5 * GLYPH_SCALE, 7 * GLYPH_SCALE, accent);
        }
    }
}

fn redraw_popover(state: &mut State) -> Result<(), String> {
    let Some(file) = &state.popover_file else {
        return Ok(());
    };
    {
        let mut mmap = unsafe { MmapMut::map_mut(file) }
            .map_err(|e| format!("cannot mmap the popover buffer: {e}"))?;
        draw_popover(
            &mut mmap,
            state.selected,
            &state.task.clone(),
            state.editing,
            state.pop_colors,
        );
    }
    // Re-attach on every redraw: a damage+commit without attach presents
    // the buffer the compositor already uploaded, not the new contents
    // (measured: selection changed in our log, pixels stayed stale).
    if let (Some(surface), Some(buffer)) = (&state.pop_surface, &state._buffer) {
        surface.attach(Some(buffer), 0, 0);
        surface.damage(0, 0, POP_W, POP_H);
        surface.commit();
    }
    Ok(())
}

/// The address of the window focused right now, for giving focus back.
fn focused_window_address() -> Option<String> {
    let out = Command::new("hyprctl").args(["-j", "activewindow"]).output().ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v["address"].as_str().filter(|a| !a.is_empty()).map(str::to_string)
}

/// Focus `addr` again if that window still exists. Best effort: the popover
/// took the keyboard while summoned, and dismissing it must put the user's
/// window back in front — net focus unchanged is the whole point.
fn restore_focus(addr: Option<&str>) {
    let Some(addr) = addr else { return };
    let Ok(out) = Command::new("hyprctl").args(["-j", "clients"]).output() else {
        return;
    };
    let Ok(clients) = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout) else {
        return;
    };
    if !clients.iter().any(|c| c["address"] == addr) {
        return;
    }
    let expr = crate::lua::focus(&format!("address:{addr}"));
    let _ = Command::new("hyprctl").args(["dispatch", &expr]).output();
}

/// Show the popover until Enter confirms, Esc dismisses, `hold` expires, or
/// a stop signal arrives. Focus taken while summoned is given back on every
/// exit path. The confirmed mode index is in the outcome.
pub fn run_popover(hold: Option<Duration>) -> Result<(PopoverOutcome, Option<String>), String> {
    install_signals();
    let prev = focused_window_address();
    let conn = Connection::connect_to_env()
        .map_err(|e| format!("cannot connect to the Wayland compositor ({e}): run inside Hyprland"))?;
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let mut state = State {
        pop_colors: PopoverColors {
            bg: theme_color("background").unwrap_or(DEFAULT_BG),
            accent: theme_accent().unwrap_or(DEFAULT_COLOR),
            muted: theme_color("muted").unwrap_or(DEFAULT_MUTED),
            fg: theme_color("foreground").unwrap_or(DEFAULT_FG),
        },
        ..Default::default()
    };
    let display = conn.display();
    let registry = display.get_registry(&qh, ());
    queue
        .roundtrip(&mut state)
        .map_err(|e| format!("Wayland registry roundtrip: {e:?}"))?;

    let compositor: wl_compositor::WlCompositor = bind(&state, &registry, &qh, "wl_compositor", 6)?;
    let shm: wl_shm::WlShm = bind(&state, &registry, &qh, "wl_shm", 1)?;
    let layer_shell: zwlr_layer_shell_v1::ZwlrLayerShellV1 =
        bind(&state, &registry, &qh, "zwlr_layer_shell_v1", 4)?;
    let _seat: wl_seat::WlSeat = bind(&state, &registry, &qh, "wl_seat", 7)?;

    let surface = compositor.create_surface(&qh, ());
    let layer = layer_shell.get_layer_surface(
        &surface,
        None,
        zwlr_layer_shell_v1::Layer::Top,
        POPOVER_NAMESPACE.to_string(),
        &qh,
        (),
    );
    layer.set_anchor(
        zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Right,
    );
    // Exclusive: the keyboard is ours while summoned (that is the point of
    // a mode switcher). Dismissal hands focus straight back (below).
    layer.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive);
    layer.set_exclusive_zone(0);
    layer.set_margin(12, 12, 0, 0);
    layer.set_size(POP_W as u32, POP_H as u32);
    state.pop_surface = Some(surface.clone());

    let stride = POP_W * 4;
    let size = stride * POP_H;
    let path = format!("/dev/shm/swoop-popover-{}", std::process::id());
    let _ = std::fs::remove_file(&path);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| format!("cannot create the popover's shm file at {path}: {e}"))?;
    file.set_len(size as u64)
        .map_err(|e| format!("cannot size the popover's shm file: {e}"))?;
    {
        let mut mmap = unsafe { MmapMut::map_mut(&file) }
            .map_err(|e| format!("cannot mmap the popover's shm file: {e}"))?;
        draw_popover(&mut mmap, 0, "", false, state.pop_colors);
    }
    let fd = file
        .as_fd()
        .try_clone_to_owned()
        .map_err(|e| format!("cannot clone the shm fd: {e}"))?;
    let pool = shm.create_pool(fd.as_fd(), size, &qh, ());
    state._shm_fd = Some(fd);
    let _ = std::fs::remove_file(&path);
    let buffer = pool.create_buffer(
        0,
        POP_W,
        POP_H,
        stride,
        wl_shm::Format::Argb8888,
        &qh,
        (),
    );
    state._pool = Some(pool);
    state._buffer = Some(buffer.clone());
    state.popover_file = file.try_clone().ok();

    // Configure-before-attach, as in run(): empty commit, ack, then buffer.
    surface.commit();
    let deadline = hold.map(|h| Instant::now() + h);
    let configured_deadline = Instant::now() + Duration::from_secs(5);
    let configured = pump_until(
        &mut queue,
        &conn,
        &mut state,
        Some(configured_deadline),
        |s| s.configured,
    )?;
    if !configured {
        if STOP.load(Ordering::SeqCst) || state.closed {
            layer.destroy();
            surface.destroy();
            let _ = conn.flush();
            restore_focus(prev.as_deref());
            return Ok((PopoverOutcome::Dismissed, prev));
        }
        return Err("the compositor never configured the popover surface".into());
    }

    surface.attach(Some(&buffer), 0, 0);
    surface.damage(0, 0, POP_W, POP_H);
    surface.commit();
    conn.flush()
        .map_err(|e| format!("cannot flush the Wayland connection: {e:?}"))?;
    eprintln!(
        "popover: {POPOVER_NAMESPACE} {}x{} mode={} (keys 1/2/3, arrows, enter, esc)",
        POP_W,
        POP_H,
        MODES[state.selected]
    );

    let outcome = loop {
        let reached = pump_until(&mut queue, &conn, &mut state, deadline, |s| {
            s.outcome.is_some() || s.dirty
        })?;
        if let Some(o) = state.outcome {
            break o;
        }
        if state.dirty {
            state.dirty = false;
            redraw_popover(&mut state)?;
            conn.flush()
                .map_err(|e| format!("cannot flush the Wayland connection: {e:?}"))?;
            continue;
        }
        if !reached {
            break PopoverOutcome::Dismissed;
        }
    };

    layer.destroy();
    surface.destroy();
    let _ = conn.flush();
    restore_focus(prev.as_deref());
    Ok((outcome, prev))
}

/// `swoop popover [--hold-ms N]`: prints `popover: selected <mode>` on
/// stdout when Enter confirms (dismissal prints nothing there).
pub fn main_popover(args: &[String]) -> i32 {
    let mut hold_ms: Option<u64> = None;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--hold-ms" => match it.next().and_then(|v| v.parse().ok()) {
                Some(v) => hold_ms = Some(v),
                None => {
                    eprintln!("--hold-ms needs a number");
                    return 2;
                }
            },
            "--help" | "-h" => {
                eprintln!("usage: swoop popover [--hold-ms N]");
                return 2;
            }
            other => {
                eprintln!("unknown argument {other}\nusage: swoop popover [--hold-ms N]");
                return 2;
            }
        }
    }
    match run_popover(hold_ms.map(Duration::from_millis)) {
        Ok((PopoverOutcome::Selected { index, task }, window)) => {
            println!("popover: selected {}", MODES[index]);
            if !task.is_empty() {
                println!("popover: task {task}");
            }
            if let Some(addr) = window {
                println!("popover: window {addr}");
            }
            0
        }
        Ok((PopoverOutcome::Dismissed, _)) => {
            eprintln!("popover: dismissed");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// `swoop overlay [--color HEX] [--hold-ms N]`.
pub fn main_overlay(args: &[String]) -> i32 {
    let mut color: Option<String> = None;
    let mut hold_ms: Option<u64> = None;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--color" => match it.next() {
                Some(v) => color = Some(v.clone()),
                None => {
                    eprintln!("--color needs a value (#rrggbb)");
                    return 2;
                }
            },
            "--hold-ms" => match it.next().and_then(|v| v.parse().ok()) {
                Some(v) => hold_ms = Some(v),
                None => {
                    eprintln!("--hold-ms needs a number");
                    return 2;
                }
            },
            "--help" | "-h" => {
                eprintln!("usage: swoop overlay [--color #rrggbb] [--hold-ms N]");
                return 2;
            }
            other => {
                eprintln!("unknown argument {other}\nusage: swoop overlay [--color #rrggbb] [--hold-ms N]");
                return 2;
            }
        }
    }
    let rgb = match resolve_color(color.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    match run(rgb, hold_ms.map(Duration::from_millis)) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globals_rejects_bad_arguments_without_connecting() {
        assert_eq!(main_globals(&["--help".into()]), 2);
        assert_eq!(main_globals(&["--wat".into()]), 2);
        assert_eq!(main_globals(&["a".into(), "b".into()]), 2);
    }

    #[test]
    fn colours_parse_with_or_without_the_hash() {
        assert_eq!(parse_hex_color("#7aa2f7"), Some([0x7a, 0xa2, 0xf7]));
        assert_eq!(parse_hex_color("FF00FF"), Some([255, 0, 255]));
        assert_eq!(parse_hex_color(" #123456 "), Some([0x12, 0x34, 0x56]));
        assert_eq!(parse_hex_color("#12345"), None);
        assert_eq!(parse_hex_color("blue"), None);
        assert_eq!(parse_hex_color(""), None);
    }

    #[test]
    fn argb_is_blue_green_red_opaque() {
        // wl_shm Argb8888 is B,G,R,A in memory on little-endian.
        assert_eq!(argb([255, 0, 255]), [255, 0, 255, 255]);
        assert_eq!(argb([0x12, 0x34, 0x56]), [0x56, 0x34, 0x12, 0xff]);
    }

    #[test]
    fn accent_comes_from_colors_toml_not_its_neighbours() {
        let toml = "mode = \"dark\"\n\
                    accent_foreground = \"#000000\"\n\
                    accent = \"#89b4fa\"\n\
                    background = \"#1e1e2e\"\n";
        assert_eq!(accent_from_toml(toml), Some([0x89, 0xb4, 0xfa]));
        let unquoted = "accent = #8d8d8d\n";
        assert_eq!(accent_from_toml(unquoted), Some([0x8d, 0x8d, 0x8d]));
        assert_eq!(accent_from_toml("background = \"#111111\"\n"), None);
    }

    #[test]
    fn popover_keys_choose_and_confirm_modes() {
        let mut st = State::default();
        st.on_key(3); // KEY_2
        assert_eq!(st.selected, 1);
        assert!(st.dirty);
        st.on_key(108); // KEY_DOWN
        assert_eq!(st.selected, 2);
        st.on_key(106); // KEY_RIGHT wraps to dry-run
        assert_eq!(st.selected, 0);
        st.on_key(28); // KEY_ENTER
        assert_eq!(
            st.outcome,
            Some(PopoverOutcome::Selected { index: 0, task: String::new() })
        );
        let mut st = State::default();
        st.on_key(1); // KEY_ESC
        assert_eq!(st.outcome, Some(PopoverOutcome::Dismissed));
    }

    #[test]
    fn popover_editing_types_into_the_task() {
        let mut st = State::default();
        st.on_key(15); // KEY_TAB: enter edit mode
        assert!(st.editing);
        st.on_key(35); // h
        st.on_key(23); // i
        st.on_key(3); // digit 2 types, does not select
        assert_eq!(st.task, "hi2");
        assert_eq!(st.selected, 0);
        st.on_key(14); // Backspace
        assert_eq!(st.task, "hi");
        st.on_key(1); // Esc leaves edit mode, does not dismiss
        assert!(!st.editing && st.outcome.is_none());
        st.on_key(28); // Enter confirms mode + task
        assert_eq!(
            st.outcome,
            Some(PopoverOutcome::Selected { index: 0, task: "hi".into() })
        );
        // Shift comes from the modifiers event, applied in evdev_char.
        assert_eq!(evdev_char(35, true), Some('H'));
        assert_eq!(evdev_char(3, true), Some('@'));
        assert_eq!(evdev_char(103, false), None, "arrows are not text");
    }

    #[test]
    fn popover_draws_the_selected_segment_in_accent() {
        let bg = [0x10, 0x10, 0x10];
        let accent = [0xaa, 0xbb, 0xcc];
        let muted = [0x33, 0x33, 0x33];
        let fg = [0xf0, 0xf0, 0xf0];
        let mut px = vec![0u8; (POP_W * POP_H * 4) as usize];
        let at = |px: &[u8], x: i32, y: i32| {
            let i = (y * POP_W + x) as usize * 4;
            [px[i + 2], px[i + 1], px[i]]
        };
        let colors = PopoverColors { bg, accent, muted, fg };
        draw_popover(&mut px, 1, "", false, colors);
        let seg = |i: i32| at(&px, SEG_X0 + i * (SEG_W + SEG_GAP) + SEG_W / 2, SEG_Y + SEG_H / 2);
        assert_eq!(seg(0), muted);
        assert_eq!(seg(1), accent);
        assert_eq!(seg(2), muted);
        assert_eq!(at(&px, 2, 2), bg);
        // Task bar: empty is all muted. "hi" renders H's stem in fg, and
        // the editing cursor block sits after the last character.
        assert_eq!(at(&px, TASK_X0 + 2, TASK_Y + 2), muted);
        draw_popover(&mut px, 1, "hi", true, colors);
        assert_eq!(at(&px, TASK_X0, TASK_Y + 1), fg, "H stem");
        assert_eq!(at(&px, TASK_X0 + 5, TASK_Y + 1), muted, "H counter");
        let cx = TASK_X0 + 2 * TASK_CHAR_W;
        assert_eq!(at(&px, cx + 5, TASK_Y + 8), accent, "editing cursor");
        draw_popover(&mut px, 1, "hi", false, colors);
        assert_eq!(at(&px, cx + 5, TASK_Y + 8), muted, "no cursor when not editing");
    }

    #[test]
    fn a_bad_explicit_colour_is_an_error_not_a_fallback() {
        // Guessing when the user named a colour would show the wrong brand.
        assert!(resolve_color(Some("banana")).is_err());
        assert_eq!(resolve_color(Some("#010203")).unwrap(), [1, 2, 3]);
    }
}

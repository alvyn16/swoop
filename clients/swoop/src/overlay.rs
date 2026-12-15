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
//! What is not here yet: the popover (mode/task controls) and anchoring the
//! companion at the action site during a session. This module is the surface
//! those will build on, proven visible and cleanly stoppable by
//! `scripts/verify-overlay.sh`.

use std::env;
use std::fs::OpenOptions;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use memmap2::MmapMut;
use rustix::event::{PollFlags, PollFd};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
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

/// The `accent` colour out of an Omarchy `colors.toml`, line-scanned (the
/// file is generated key/value pairs; a TOML parser for one key is not
/// worth a dependency). `accent_foreground` and friends do not count.
pub fn accent_from_toml(text: &str) -> Option<[u8; 3]> {
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("accent") else {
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

/// The current Omarchy theme's accent, from wherever this install keeps the
/// generated current theme (state dir first, then config dir).
pub fn theme_accent() -> Option<[u8; 3]> {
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
            if let Some(c) = accent_from_toml(&text) {
                return Some(c);
            }
        }
    }
    None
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
    fn a_bad_explicit_colour_is_an_error_not_a_fallback() {
        // Guessing when the user named a colour would show the wrong brand.
        assert!(resolve_color(Some("banana")).is_err());
        assert_eq!(resolve_color(Some("#010203")).unwrap(), [1, 2, 3]);
    }
}

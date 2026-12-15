//! Acting on Omarchy, without moving the pointer or the focus.
//!
//! Both mechanisms are Hyprland-native and address the target window by
//! class, so nothing the user is doing loses focus:
//!
//! - **Shortcuts** go through `hl.dsp.send_shortcut` with a `class:` selector.
//! - **Text** goes through the same dispatcher, one key stroke per character:
//!   `h`, `SHIFT 1`, `space`, and so on ([`crate::keys::text_keys`]).
//!
//! `wtype` is not used. On this build (wtype 0.4, Hyprland 0.57) it silently
//! types nothing for uppercase, digits and symbols — exit 0, no stderr — so a
//! sentence arrived as its lowercase fragments. Hyprland's injection has no
//! such defect, and because it can target a window it does not need the
//! focus-and-restore dance that `wtype` did.
//!
//! Clicks by coordinate have no backgroundequivalent: Hyprland exposes no
//! pointer dispatcher to target a window with, so a coordinate click is
//! drive-mode only — a `zwlr_virtual_pointer` driving the one visible cursor
//! (see `post_drive`). Background mode clicks through AT-SPI element actions
//! in [`crate::ax`] instead, and refuses coordinates with a reason.

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use freefall_client_core::backend::Input;
use freefall_client_core::lines::Button;
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;
use wayland_client::protocol::{wl_output, wl_pointer, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1, zwlr_virtual_pointer_v1,
};

use crate::hypr;
use crate::keys::{self, Action};
use crate::lua;

/// How many key strokes go into one `hyprctl` call. A single argv element is
/// capped at 128 KiB, and each stroke is a few dozen bytes.
const KEYS_PER_DISPATCH: usize = 500;

pub struct HyprlandInput {
    /// The Hyprland window selector to act in: `class:zen`, or `pid:1234`
    /// for an app that reports no class (some do; measured live).
    pub selector: Option<String>,
    /// Set by the stop socket. Checked between actions and while sleeping, so
    /// a stop does not have to wait for a `wait 5000` to finish.
    pub stop: Option<Arc<AtomicBool>>,
    /// Drive mode only: the virtual pointer, created on first use. Its
    /// buttons are tracked so `release_all` can let go of them on stop.
    pub pointer: Option<Box<PointerState>>,
}

/// evdev button codes for the virtual pointer.
fn button_code(b: Button) -> u32 {
    match b {
        Button::Left => 272,
        Button::Right => 273,
        Button::Middle => 274,
    }
}

fn button_name(b: Button) -> &'static str {
    match b {
        Button::Left => "mouse_left",
        Button::Right => "mouse_right",
        Button::Middle => "mouse_middle",
    }
}

#[derive(Default)]
struct PtrState {
    globals: Vec<(u32, String, u32)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for PtrState {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            state.globals.push((name, interface, version));
        }
    }
}

wayland_client::delegate_noop!(PtrState: ignore wl_output::WlOutput);
wayland_client::delegate_noop!(PtrState: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(PtrState: zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1);
wayland_client::delegate_noop!(PtrState: ignore zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1);

/// The drive-mode virtual pointer: one compositor connection, one pointer
/// bound to the first output. Absolute motion is output-local, so global
/// points are offset by that output's origin (multi-output drive — picking
/// the pointer's output per point — is a later step).
pub struct PointerState {
    conn: Connection,
    queue: EventQueue<PtrState>,
    state: PtrState,
    vptr: zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
    origin: (f64, f64),
    extent: (u32, u32),
    started: Instant,
    held: Vec<Button>,
}

impl PointerState {
    fn now_ms(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    fn flush(&mut self) -> Result<(), String> {
        self.conn
            .flush()
            .map_err(|e| format!("flushing the virtual pointer: {e:?}"))?;
        for _ in 0..64 {
            match self.queue.dispatch_pending(&mut self.state) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => return Err(format!("dispatching pointer events: {e:?}")),
            }
        }
        Ok(())
    }

    fn motion(&mut self, gx: f64, gy: f64) -> Result<(), String> {
        // zwlr_virtual_pointer motion_absolute takes output-local uints
        // plus the output's extents in the same units.
        let lx = (gx - self.origin.0).round().max(0.0) as u32;
        let ly = (gy - self.origin.1).round().max(0.0) as u32;
        self.vptr
            .motion_absolute(self.now_ms(), lx, ly, self.extent.0, self.extent.1);
        self.flush()
    }

    fn set_button(&mut self, b: Button, pressed: bool) -> Result<(), String> {
        self.vptr.button(
            self.now_ms(),
            button_code(b),
            if pressed {
                wl_pointer::ButtonState::Pressed
            } else {
                wl_pointer::ButtonState::Released
            },
        );
        self.flush()
    }

    fn scroll(&mut self, dx: i64, dy: i64) -> Result<(), String> {
        if dx != 0 {
            self.vptr.axis(
                self.now_ms(),
                wl_pointer::Axis::HorizontalScroll,
                dx as f64 * 120.0,
            );
        }
        if dy != 0 {
            self.vptr.axis(
                self.now_ms(),
                wl_pointer::Axis::VerticalScroll,
                dy as f64 * 120.0,
            );
        }
        self.flush()
    }
}

/// The error the session reports for a command cut short by the user. The
/// wording matches core's own refusal, so the brain sees one kind of answer.
const STOPPED: &str = "bad_command: stopped by the user";

impl HyprlandInput {
    fn selector(&self) -> Result<String, String> {
        self.selector
            .clone()
            .ok_or_else(|| "no target app: acting needs --private NAME on Omarchy".to_string())
    }

    /// A selector for a bare NAME (`swoop type zen ...`): a window class,
    /// unless it already carries a `class:`/`pid:` prefix.
    pub fn selector_for(name: &str) -> String {
        if name.starts_with("class:") || name.starts_with("pid:") {
            name.to_string()
        } else {
            format!("class:{name}")
        }
    }

    /// `hyprctl dispatch <lua>`. The expression is one argv element, never a
    /// shell string, so nothing in a window class can become a command.
    fn dispatch(expr: &str) -> Result<String, String> {
        let out = Command::new("hyprctl")
            .args(["dispatch", expr])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run hyprctl: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        // hyprctl reports a refused dispatch on stdout and still exits 0, so
        // the text is the check, not the status. A warning matters too: for
        // text it means "window not found", i.e. the characters went nowhere.
        if text.contains("error:") || text.contains("warning:") {
            return Err(format!("Hyprland refused {expr}: {text}"));
        }
        Ok(text)
    }

    /// Type text into the window, without focusing it.
    pub fn type_text(&self, text: &str) -> Result<(), String> {
        Self::type_into(&self.selector()?, text)
    }

    /// Sleep, but notice a stop within one slice. `post` runs synchronously, so
    /// a plain sleep would hold the stop hostage for its whole duration.
    fn sleep_interruptible(ms: u64, stop: Option<&AtomicBool>) -> Result<(), String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        loop {
            if stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
                return Err(STOPPED.into());
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(std::time::Duration::from_millis(25)));
        }
    }

    fn check_stop(&self) -> Result<(), String> {
        match self.stop.as_deref().is_some_and(|s| s.load(Ordering::Relaxed)) {
            true => Err(STOPPED.into()),
            false => Ok(()),
        }
    }

    fn type_into(selector: &str, text: &str) -> Result<(), String> {
        let keys = keys::text_keys(text)?;
        for chunk in keys.chunks(KEYS_PER_DISPATCH) {
            Self::dispatch(&lua::type_keys(chunk, selector))?;
        }
        Ok(())
    }
}

impl Input for HyprlandInput {
    fn name(&self) -> &'static str {
        "hyprland"
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        _target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        if mode == Mode::Drive {
            self.post_drive(events)?;
            return Ok("hyprland-drive");
        }
        let selector = self.selector()?;
        self.post_keyboard_events(events, &selector)?;
        Ok(match mode {
            Mode::Background => "hyprland-background",
            _ => "hyprland",
        })
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        let Some(p) = &mut self.pointer else {
            return Ok(Vec::new());
        };
        let held = std::mem::take(&mut p.held);
        let mut names = Vec::new();
        for b in held {
            p.set_button(b, false)?;
            names.push(button_name(b).to_string());
        }
        Ok(names)
    }

}

impl HyprlandInput {
    /// Keyboard/text/sleep events through Hyprland injection (background
    /// mode, and the keyboard half of drive batches).
    fn post_keyboard_events(
        &mut self,
        events: &[PlannedEvent],
        selector: &str,
    ) -> Result<(), String> {
        let actions = keys::actions(events)?;
        for action in &actions {
            self.check_stop()?;
            match action {
                Action::Combo { mods, key } => {
                    Self::dispatch(&lua::send_shortcut(mods, key, selector))?;
                }
                Action::Text(text) => Self::type_into(selector, text)?,
                Action::Sleep(ms) => Self::sleep_interruptible(*ms, self.stop.as_deref())?,
            }
        }
        Ok(())
    }

    /// Drive mode: pointer events go to the visible cursor via the virtual
    /// pointer; keyboard events keep going through window-targeted
    /// injection. Event order across the two paths is preserved.
    fn post_drive(&mut self, events: &[PlannedEvent]) -> Result<(), String> {
        let selector = self.selector()?;
        let mut i = 0;
        while i < events.len() {
            self.check_stop()?;
            match &events[i] {
                PlannedEvent::MouseMove { x, y } => {
                    let (x, y) = (*x, *y);
                    self.ensure_pointer()?.motion(x, y)?;
                    i += 1;
                }
                PlannedEvent::MouseDown { button } => {
                    let b = *button;
                    // A beat after the motion so the compositor's hit test
                    // has caught up before the press lands (measured:
                    // back-to-back motion+press sometimes presses nothing).
                    Self::sleep_interruptible(30, self.stop.as_deref())?;
                    let p = self.ensure_pointer()?;
                    p.set_button(b, true)?;
                    if !p.held.contains(&b) {
                        p.held.push(b);
                    }
                    i += 1;
                }
                PlannedEvent::MouseUp { button } => {
                    let b = *button;
                    // Hold the press a human-scale beat: sub-millisecond
                    // down+up pairs intermittently fail to activate widgets.
                    Self::sleep_interruptible(50, self.stop.as_deref())?;
                    let p = self.ensure_pointer()?;
                    p.set_button(b, false)?;
                    p.held.retain(|h| h != &b);
                    i += 1;
                }
                PlannedEvent::Scroll { dx, dy } => {
                    let (dx, dy) = (*dx, *dy);
                    self.ensure_pointer()?.scroll(dx, dy)?;
                    i += 1;
                }
                _ => {
                    let start = i;
                    while i < events.len()
                        && !matches!(
                            events[i],
                            PlannedEvent::MouseMove { .. }
                                | PlannedEvent::MouseDown { .. }
                                | PlannedEvent::MouseUp { .. }
                                | PlannedEvent::Scroll { .. }
                        )
                    {
                        i += 1;
                    }
                    self.post_keyboard_events(&events[start..i], &selector)?;
                }
            }
        }
        Ok(())
    }

    // Checked just above; the borrow checker cannot see through the
    // is_some guard, and the helper-function form hits the Polonius case.
    #[allow(clippy::unnecessary_unwrap)]
    fn ensure_pointer(&mut self) -> Result<&mut PointerState, String> {
        if self.pointer.is_some() {
            return Ok(self.pointer.as_mut().unwrap());
        }
        let conn = Connection::connect_to_env().map_err(|e| {
            format!("cannot connect for the virtual pointer ({e:?}): run inside Hyprland")
        })?;
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let mut state = PtrState::default();
        let display = conn.display();
        let registry = display.get_registry(&qh, ());
        queue
            .roundtrip(&mut state)
            .map_err(|e| format!("Wayland registry roundtrip: {e:?}"))?;
        let find = |iface: &str| {
            state
                .globals
                .iter()
                .find(|(_, i, _)| i == iface)
                .map(|(n, _, v)| (*n, *v))
        };
        let (out_name, out_ver) =
            find("wl_output").ok_or("the compositor offers no wl_output")?;
        let (seat_name, seat_ver) =
            find("wl_seat").ok_or("the compositor offers no wl_seat")?;
        let (mgr_name, mgr_ver) = find("zwlr_virtual_pointer_manager_v1").ok_or(
            "the compositor offers no virtual pointer (drive clicks unavailable)",
        )?;
        let output = registry.bind::<wl_output::WlOutput, (), PtrState>(
            out_name,
            out_ver.min(4),
            &qh,
            (),
        );
        let seat =
            registry.bind::<wl_seat::WlSeat, (), PtrState>(seat_name, seat_ver.min(7), &qh, ());
        let manager = registry.bind::<zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1, (), PtrState>(
            mgr_name,
            mgr_ver.min(2),
            &qh,
            (),
        );
        let vptr = manager.create_virtual_pointer_with_output(Some(&seat), Some(&output), &qh, ());
        let (origin, extent) = hypr::monitors()
            .ok()
            .and_then(|ms| ms.into_iter().next())
            .map(|m| {
                (
                    (m.x, m.y),
                    (m.logical_width().round() as u32, m.logical_height().round() as u32),
                )
            })
            .unwrap_or(((0.0, 0.0), (0, 0)));
        self.pointer = Some(Box::new(PointerState {
            conn,
            queue,
            state,
            vptr,
            origin,
            extent,
            started: Instant::now(),
            held: Vec::new(),
        }));
        Ok(self.pointer.as_mut().unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hypr;

    #[test]
    fn acting_without_a_target_says_what_is_missing() {
        let mut i = HyprlandInput { selector: None, stop: None, pointer: None };
        let e = i
            .post(
                &[PlannedEvent::KeyDown { key: "a".into() }],
                Mode::Background,
                None,
            )
            .unwrap_err();
        assert!(e.contains("--private"), "{e}");
    }

    #[test]
    fn drive_buttons_use_evdev_codes() {
        assert_eq!(button_code(Button::Left), 272);
        assert_eq!(button_code(Button::Right), 273);
        assert_eq!(button_code(Button::Middle), 274);
        assert_eq!(button_name(Button::Left), "mouse_left");
    }

    #[test]
    fn the_window_class_becomes_a_selector() {
        // A bare name is a class; a classless app is addressed by pid.
        assert_eq!(HyprlandInput::selector_for("zen"), "class:zen");
        assert_eq!(HyprlandInput::selector_for("class:zen"), "class:zen");
        assert_eq!(HyprlandInput::selector_for("pid:1234"), "pid:1234");
        let i = HyprlandInput { selector: Some("class:zen".into()), stop: None, pointer: None };
        assert_eq!(i.selector().unwrap(), "class:zen");
    }

    #[test]
    fn a_stop_cuts_a_wait_short() {
        // The stop socket must not have to wait for `wait 5000`.
        let flag = Arc::new(AtomicBool::new(false));
        let setter = flag.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(40));
            setter.store(true, Ordering::Relaxed);
        });
        let started = std::time::Instant::now();
        let e = HyprlandInput::sleep_interruptible(5000, Some(&flag)).unwrap_err();
        assert!(e.contains("stopped by the user"), "{e}");
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "{:?}", started.elapsed());
    }

    #[test]
    fn a_wait_without_a_stop_still_waits() {
        let started = std::time::Instant::now();
        HyprlandInput::sleep_interruptible(60, None).unwrap();
        assert!(started.elapsed() >= std::time::Duration::from_millis(55));
    }

    #[test]
    fn a_stop_before_a_command_posts_nothing() {
        let mut i = HyprlandInput {
            selector: Some("class:a-window-that-does-not-exist".into()),
            stop: Some(Arc::new(AtomicBool::new(true))),
            pointer: None,
        };
        let e = i
            .post(
                &[PlannedEvent::KeyDown { key: "a".into() }],
                Mode::Background,
                None,
            )
            .unwrap_err();
        assert!(e.contains("stopped by the user"), "{e}");
    }

    #[test]
    fn the_class_resolver_matches_what_hyprctl_reports() {
        // Sanity: each live window takes the selector its own fields imply.
        // A window with a class is addressed by it; a classless one (some apps
        // report a pid and no class at all — measured live) by pid. The false
        // assumption this replaces: that classless means pid 0.
        if let Ok(windows) = hypr::windows() {
            for w in &windows {
                let sel = if w.class.is_empty() {
                    (w.pid != 0).then(|| format!("pid:{}", w.pid))
                } else {
                    Some(format!("class:{}", w.class))
                };
                if let Some(sel) = sel {
                    let i = HyprlandInput { selector: Some(sel.clone()), stop: None, pointer: None };
                    assert_eq!(i.selector().unwrap(), sel);
                }
            }
        }
    }
}

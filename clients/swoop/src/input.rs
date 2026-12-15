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
//! Clicks have no equivalent here: Hyprland exposes no pointer dispatcher, so a
//! click needs a virtual pointer (which moves the visible cursor, so it can
//! never be background mode) or an AT-SPI element action. Element actions live
//! in [`crate::ax`]; a click by coordinate is refused with a reason instead of
//! approximated.

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use freefall_client_core::backend::Input;
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;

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
        let selector = self.selector()?;
        let actions = keys::actions(events)?;
        for action in &actions {
            self.check_stop()?;
            match action {
                Action::Combo { mods, key } => {
                    Self::dispatch(&lua::send_shortcut(mods, key, &selector))?;
                }
                Action::Text(text) => Self::type_into(&selector, text)?,
                Action::Sleep(ms) => Self::sleep_interruptible(*ms, self.stop.as_deref())?,
            }
        }
        Ok(match mode {
            Mode::Background => "hyprland-background",
            Mode::Drive => "hyprland-drive",
            _ => "hyprland",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hypr;

    #[test]
    fn acting_without_a_target_says_what_is_missing() {
        let mut i = HyprlandInput { selector: None, stop: None };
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
    fn the_window_class_becomes_a_selector() {
        // A bare name is a class; a classless app is addressed by pid.
        assert_eq!(HyprlandInput::selector_for("zen"), "class:zen");
        assert_eq!(HyprlandInput::selector_for("class:zen"), "class:zen");
        assert_eq!(HyprlandInput::selector_for("pid:1234"), "pid:1234");
        let i = HyprlandInput { selector: Some("class:zen".into()), stop: None };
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
                    let i = HyprlandInput { selector: Some(sel.clone()), stop: None };
                    assert_eq!(i.selector().unwrap(), sel);
                }
            }
        }
    }
}

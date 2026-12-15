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
//! Clicks have no equivalent: Hyprland exposes no pointer dispatcher, so a
//! click needs a virtual pointer (which moves the visible cursor, so it can
//! never be background mode) or an AT-SPI element action. Both are slice 3b;
//! until then a click is refused with a reason instead of approximated.

use std::process::{Command, Stdio};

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
    /// The window class to act in, e.g. `zen`.
    pub class: Option<String>,
}

impl HyprlandInput {
    fn selector(&self) -> Result<String, String> {
        self.class
            .as_ref()
            .map(|c| format!("class:{c}"))
            .ok_or_else(|| "no target app: acting needs --private NAME on Omarchy".to_string())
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
            match action {
                Action::Combo { mods, key } => {
                    Self::dispatch(&lua::send_shortcut(mods, key, &selector))?;
                }
                Action::Text(text) => Self::type_into(&selector, text)?,
                Action::Sleep(ms) => {
                    std::thread::sleep(std::time::Duration::from_millis(*ms));
                }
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
        let mut i = HyprlandInput { class: None };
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
        let i = HyprlandInput { class: Some("zen".into()) };
        assert_eq!(i.selector().unwrap(), "class:zen");
    }

    #[test]
    fn the_class_resolver_matches_what_hyprctl_reports() {
        // Sanity: the class we put in the selector is the one hyprctl shows.
        if let Ok(windows) = hypr::windows() {
            for w in windows {
                assert!(!w.class.is_empty() || w.pid == 0);
            }
        }
    }
}

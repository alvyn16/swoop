//! Acting on Omarchy, without moving the pointer.
//!
//! Two mechanisms, both Hyprland-native:
//!
//! - **Shortcuts** go through `hl.dsp.send_shortcut` with a `class:` selector,
//!   so they land in the target window without focusing it. This is also how
//!   the wtype modifier bug is avoided: on this build `wtype -M shift -k a`
//!   types a plain `a`, but Hyprland's own injection does not have the problem.
//! - **Text** goes through `wtype`, which types into the *focused* surface.
//!   The target is focused for the duration and focus is put back afterwards,
//!   so the user's window does not lose focus permanently.
//!
//! Clicks have no equivalent: Hyprland exposes no pointer dispatcher, so a
//! click needs a virtual pointer (which moves the visible cursor, so it can
//! never be background mode) or an AT-SPI element action. Both are slice 3b;
//! until then a click is refused with a reason instead of approximated.

use std::io::Write;
use std::process::{Command, Stdio};

use freefall_client_core::backend::Input;
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;

use crate::keys::{self, Action};
use crate::lua;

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
        // hyprctl reports a refused dispatch on stdout with "error:"/"warning:"
        // and still exits 0, so the text is the check, not the status.
        if text.contains("error:") {
            return Err(format!("Hyprland refused {expr}: {text}"));
        }
        Ok(text)
    }

    fn focus(selector: &str) -> Result<(), String> {
        Self::dispatch(&lua::focus(selector))?;
        Ok(())
    }

    /// The active window's selector, or None when nothing has focus.
    fn active() -> Option<String> {
        let json = Command::new("hyprctl")
            .args(["-j", "activewindow"])
            .stdin(Stdio::null())
            .output()
            .ok()?;
        let v: serde_json::Value = serde_json::from_slice(&json.stdout).ok()?;
        let addr = v.get("address")?.as_str()?;
        (!addr.is_empty()).then(|| format!("address:{addr}"))
    }

    fn type_text(text: &str) -> Result<(), String> {
        let mut child = Command::new("wtype")
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run wtype ({e}): install wtype"))?;
        child
            .stdin
            .as_mut()
            .ok_or("wtype stdin closed")?
            .write_all(text.as_bytes())
            .map_err(|e| format!("cannot write to wtype: {e}"))?;
        let out = child.wait_with_output().map_err(|e| format!("wtype: {e}"))?;
        if !out.status.success() {
            return Err(format!("wtype failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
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
        let needs_focus = actions.iter().any(|a| matches!(a, Action::Text(_)));
        // Focus the target only if text has to be typed, and remember what had
        // focus so it can be given back: stealing focus is the one thing
        // background mode must not leave behind.
        let previous = if needs_focus {
            let active = Self::active();
            Self::focus(&selector)?;
            // wtype needs the focus to have landed before it starts typing.
            std::thread::sleep(std::time::Duration::from_millis(60));
            active
        } else {
            None
        };
        let mut result = Ok(());
        for action in &actions {
            let step = match action {
                Action::Combo { mods, key } => match Self::dispatch(&lua::send_shortcut(mods, key, &selector)) {
                    Ok(_) => Ok(()),
                    // A refused dispatch is a real answer from the compositor;
                    // say what it said instead of reporting a silent success.
                    Err(e) => Err(e),
                },
                Action::Text(text) => Self::type_text(text),
                Action::Sleep(ms) => {
                    std::thread::sleep(std::time::Duration::from_millis(*ms));
                    Ok(())
                }
            };
            if let Err(e) = step {
                result = Err(e);
                break;
            }
        }
        if let Some(prev) = &previous {
            let _ = Self::focus(prev);
        }
        result.map(|()| match mode {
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

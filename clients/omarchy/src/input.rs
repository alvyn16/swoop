//! Input for Omarchy. Slice 1 is dry-run only, so this refuses to act rather
//! than half-acting: a wrong click in someone's mail client is not a bug we
//! can fix later.
//!
//! Slice 3 fills this in with `wtype` (virtual-keyboard protocol; types text
//! and keys into the focused surface without moving the pointer) and
//! `hyprctl dispatch` (focus a window by class or address, send shortcuts).
//! Pointer actions go through the virtual-pointer protocol, and stay refused
//! in background mode.

use freefall_client_core::backend::Input;
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;

pub struct HyprlandInput;

impl Input for HyprlandInput {
    fn name(&self) -> &'static str {
        "hyprland"
    }

    fn post(
        &mut self,
        _events: &[PlannedEvent],
        mode: Mode,
        _target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        Err(match mode {
            Mode::Background => {
                "background input is not wired on Omarchy yet (fork slice 3: wtype + hyprctl dispatch)".into()
            }
            Mode::Drive => "Drive mode needs a consent flow, which this client does not have yet".into(),
            other => format!("{} input is not wired on Omarchy yet", other.as_str()),
        })
    }
}

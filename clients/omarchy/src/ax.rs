//! Accessibility for Omarchy: not wired yet.
//!
//! Slice 3 adds AT-SPI over D-Bus, restricted to the bound target's own
//! connections (upstream's `clients/linux/src/atspi*.rs` is the reference).
//! Until then the brain acts by coordinates only, which is honest: reporting
//! an element tree it cannot read would make the planner click on numbers that
//! mean nothing.

use freefall_client_core::backend::{AxAction, Accessibility};
use freefall_client_core::privacy::{AxNode, TargetBinding};
use freefall_client_core::protocol::AxElement;

pub struct NoAccessibility;

const WHY: &str =
    "accessibility is not wired on Omarchy yet (fork slice 3: AT-SPI); act by coordinates for now";

impl Accessibility for NoAccessibility {
    fn tree(
        &mut self,
        _target: TargetBinding,
        _region: [f64; 4],
        _frame: [u32; 2],
    ) -> Result<Vec<AxNode>, String> {
        Err(WHY.into())
    }

    fn act(
        &mut self,
        _target: TargetBinding,
        _element: &AxElement,
        _action: &AxAction,
    ) -> Result<&'static str, String> {
        Err(WHY.into())
    }
}

//! Accessibility for Omarchy: not wired yet.
//!
//! Slice 3b adds AT-SPI over D-Bus, restricted to the bound target's own
//! connections (upstream's `clients/linux/src/atspi*.rs` is the reference).
//! Until then `tree` answers with an empty table rather than an error: the
//! brain asks every session, and an error aborts the whole task, while an empty
//! table says "no elements here" and the planner falls back to coordinates.
//! Acting on an element is still refused — there are no elements to act on, and
//! inventing one would make the planner click on numbers that mean nothing.

use freefall_client_core::backend::{AxAction, Accessibility};
use freefall_client_core::privacy::{AxNode, TargetBinding};
use freefall_client_core::protocol::AxElement;

pub struct NoAccessibility;

const WHY: &str =
    "accessibility is not wired on Omarchy yet (fork slice 3b: AT-SPI); act by coordinates for now";

impl Accessibility for NoAccessibility {
    fn tree(
        &mut self,
        _target: TargetBinding,
        _region: [f64; 4],
        _frame: [u32; 2],
    ) -> Result<Vec<AxNode>, String> {
        // An empty tree, not an error. The brain asks every session; refusing
        // here aborts the whole task, while an empty table says "no elements"
        // and the planner falls back to coordinates, which is what this build
        // can actually do. Returning elements it cannot read would be the lie.
        Ok(Vec::new())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_tree_is_an_answer_not_a_failure() {
        // A refusal here kills the task at the brain; an empty table is the
        // truthful "I cannot see elements" that makes it use coordinates.
        let t = TargetBinding { pid: 1, start_time: 2 };
        assert!(NoAccessibility.tree(t, [0.0, 0.0, 10.0, 10.0], [10, 10]).unwrap().is_empty());
    }

    #[test]
    fn acting_on_an_element_is_still_refused() {
        let e = NoAccessibility
            .act(
                TargetBinding { pid: 1, start_time: 2 },
                &AxElement::default(),
                &AxAction::Press,
            )
            .unwrap_err();
        assert!(e.contains("AT-SPI"), "{e}");
    }
}

//! Brain key names to Hyprland's, and a command batch to ordered actions.
//!
//! The brain writes macOS-flavoured names (`cmd+t`, `press return`, `left`)
//! because the macOS app is the reference client. Hyprland and libxkbcommon
//! want keysym names, and its modifier is `SUPER`, not `cmd`. This module is
//! the translation, and it is pure so the table is tested without a session.
//!
//! Verified against Hyprland 0.57 through `hl.dsp.send_shortcut`, whose own
//! error text showed `mods` is a string (`"CTRL"`, `"CTRL SHIFT"`), not a
//! table, and that `window` takes a `class:NAME` selector.

use freefall_client_core::plan::PlannedEvent;

/// One thing to do, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// A shortcut, sent to the target window without focusing it.
    Combo { mods: String, key: String },
    /// Literal text, typed as key shortcuts into the target window. It is not
    /// focused for the duration, so nothing the user is doing is interrupted.
    Text(String),
    Sleep(u64),
}

/// Brain modifier name to Hyprland's. `cmd` is the macOS name for Super.
pub fn modifier(name: &str) -> Option<&'static str> {
    match name {
        "cmd" | "command" | "super" | "win" | "meta" => Some("SUPER"),
        "ctrl" | "control" => Some("CTRL"),
        "shift" => Some("SHIFT"),
        "alt" | "option" | "opt" => Some("ALT"),
        _ => None,
    }
}

/// Brain key name to (keysym, modifiers the symbol needs on a US layout).
///
/// The brain collapses `=` and `+` onto one code, and `[`/`]` are unshifted on
/// it, so the pair is spelled out here rather than derived.
pub fn keysym(name: &str) -> Option<(String, &'static [&'static str])> {
    const NONE: &[&str] = &[];
    const SHIFT: &[&str] = &["SHIFT"];
    const TABLE: &[(&str, &str, &[&str])] = &[
        // named keys
        ("return", "Return", NONE),
        ("enter", "Return", NONE),
        ("tab", "Tab", NONE),
        ("space", "space", NONE),
        ("escape", "Escape", NONE),
        ("esc", "Escape", NONE),
        ("delete", "BackSpace", NONE),
        ("backspace", "BackSpace", NONE),
        ("forwarddelete", "Delete", NONE),
        ("home", "Home", NONE),
        ("end", "End", NONE),
        ("pageup", "Prior", NONE),
        ("pagedown", "Next", NONE),
        ("left", "Left", NONE),
        ("right", "Right", NONE),
        ("up", "Up", NONE),
        ("down", "Down", NONE),
        ("capslock", "Caps_Lock", NONE),
        ("help", "Help", NONE),
        // punctuation that needs shift on a US layout
        ("+", "equal", SHIFT),
        ("=", "equal", NONE),
        ("-", "minus", NONE),
        ("_", "minus", SHIFT),
        ("{", "bracketleft", SHIFT),
        ("[", "bracketleft", NONE),
        ("}", "bracketright", SHIFT),
        ("]", "bracketright", NONE),
        ("|", "backslash", SHIFT),
        ("\\", "backslash", NONE),
        (":", "semicolon", SHIFT),
        (";", "semicolon", NONE),
        ("\"", "apostrophe", SHIFT),
        ("'", "apostrophe", NONE),
        ("<", "comma", SHIFT),
        (",", "comma", NONE),
        (">", "period", SHIFT),
        (".", "period", NONE),
        ("?", "slash", SHIFT),
        ("/", "slash", NONE),
        ("~", "grave", SHIFT),
        ("`", "grave", NONE),
    ];
    if let Some((_, sym, mods)) = TABLE.iter().find(|(n, _, _)| *n == name) {
        return Some(((*sym).to_string(), mods));
    }
    // Letters, digits and f1-f24 are named as themselves.
    let simple = name.chars().count() == 1 && name.chars().all(|c| c.is_ascii_alphanumeric());
    let fkey = name.len() >= 2 && name.starts_with('f') && name[1..].chars().all(|c| c.is_ascii_digit());
    if simple {
        return Some((name.to_string(), NONE));
    }
    fkey.then(|| (name.to_ascii_uppercase(), NONE))
}

/// Literal text as the key strokes that type it on a US layout.
///
/// This exists because `wtype` is unusable here: on this build it silently
/// types nothing for uppercase, digits and symbols (`rc=0`, no stderr), so a
/// sentence would arrive as its lowercase fragments. Hyprland's own injection
/// has no such defect, and `send_shortcut` can address a window directly, so
/// each character becomes a `(mods, key)` pair and the text is typed without
/// moving focus — the same mechanism as a shortcut, with `SHIFT` where the
/// character needs it.
///
/// Characters outside the US layout are refused, not dropped: an IME or a
/// dead-key compose needs a different path (slice 3c), and typing the wrong
/// character is worse than saying so.
pub fn text_keys(text: &str) -> Result<Vec<(String, String)>, String> {
    const NONE: &[&str] = &[];
    const SHIFT: &[&str] = &["SHIFT"];
    let mut out = Vec::with_capacity(text.chars().count());
    for c in text.chars() {
        let (key, mods): (String, &[&str]) = match c {
            'a'..='z' | '0'..='9' => (c.to_string(), NONE),
            'A'..='Z' => (c.to_ascii_lowercase().to_string(), SHIFT),
            ' ' => ("space".into(), NONE),
            '\n' => ("Return".into(), NONE),
            '\t' => ("Tab".into(), NONE),
            '!' => ("1".into(), SHIFT),
            '@' => ("2".into(), SHIFT),
            '#' => ("3".into(), SHIFT),
            '$' => ("4".into(), SHIFT),
            '%' => ("5".into(), SHIFT),
            '^' => ("6".into(), SHIFT),
            '&' => ("7".into(), SHIFT),
            '*' => ("8".into(), SHIFT),
            '(' => ("9".into(), SHIFT),
            ')' => ("0".into(), SHIFT),
            '-' => ("minus".into(), NONE),
            '_' => ("minus".into(), SHIFT),
            '=' => ("equal".into(), NONE),
            '+' => ("equal".into(), SHIFT),
            '[' => ("bracketleft".into(), NONE),
            '{' => ("bracketleft".into(), SHIFT),
            ']' => ("bracketright".into(), NONE),
            '}' => ("bracketright".into(), SHIFT),
            '\\' => ("backslash".into(), NONE),
            '|' => ("backslash".into(), SHIFT),
            ';' => ("semicolon".into(), NONE),
            ':' => ("semicolon".into(), SHIFT),
            '\'' => ("apostrophe".into(), NONE),
            '"' => ("apostrophe".into(), SHIFT),
            ',' => ("comma".into(), NONE),
            '<' => ("comma".into(), SHIFT),
            '.' => ("period".into(), NONE),
            '>' => ("period".into(), SHIFT),
            '/' => ("slash".into(), NONE),
            '?' => ("slash".into(), SHIFT),
            '`' => ("grave".into(), NONE),
            '~' => ("grave".into(), SHIFT),
            other => {
                return Err(format!(
                    "cannot type {other:?} through Hyprland's key injection: it is not on a US layout (compose and IME are slice 3c)"
                ));
            }
        };
        out.push((mods.join(" "), key));
    }
    Ok(out)
}

/// Turn one command's events into ordered actions.
///
/// Refuses a modifier held across commands (`hold control`): Hyprland injects
/// one complete shortcut per dispatch and releases what it pressed, so there
/// is no state to hold.
pub fn actions(events: &[PlannedEvent]) -> Result<Vec<Action>, String> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut held: Vec<&'static str> = Vec::new();
    let flush = |text: &mut String, out: &mut Vec<Action>| {
        if !text.is_empty() {
            out.push(Action::Text(std::mem::take(text)));
        }
    };
    for e in events {
        match e {
            PlannedEvent::Unicode { text: t } => text.push_str(t),
            PlannedEvent::KeyDown { key } => {
                if let Some(m) = modifier(key) {
                    if !held.contains(&m) {
                        held.push(m);
                    }
                    continue;
                }
                flush(&mut text, &mut out);
                let (sym, implied) = keysym(key)
                    .ok_or_else(|| format!("unknown key {key:?} for Hyprland"))?;
                let mut mods: Vec<&str> = held.clone();
                for m in implied {
                    if !mods.contains(m) {
                        mods.push(m);
                    }
                }
                out.push(Action::Combo {
                    mods: mods.join(" "),
                    key: sym,
                });
            }
            PlannedEvent::KeyUp { key } => {
                if let Some(m) = modifier(key) {
                    held.retain(|h| *h != m);
                }
            }
            PlannedEvent::Sleep { ms } => {
                flush(&mut text, &mut out);
                out.push(Action::Sleep(*ms));
            }
            other => {
                return Err(format!(
                    "{other} needs the pointer backend, which is not wired yet (fork slice 3b); refusing rather than moving your cursor"
                ));
            }
        }
    }
    flush(&mut text, &mut out);
    if !held.is_empty() {
        return Err(format!(
            "cannot hold {} across commands on Hyprland: each injected shortcut is complete in itself",
            held.join("+").to_lowercase()
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down(key: &str) -> PlannedEvent {
        PlannedEvent::KeyDown { key: key.into() }
    }
    fn up(key: &str) -> PlannedEvent {
        PlannedEvent::KeyUp { key: key.into() }
    }

    #[test]
    fn cmd_and_ctrl_become_hyprland_modifiers() {
        assert_eq!(modifier("cmd"), Some("SUPER"));
        assert_eq!(modifier("control"), Some("CTRL"));
        assert_eq!(modifier("nonsense"), None);
    }

    #[test]
    fn a_combo_becomes_one_shortcut() {
        // `press cmd+t` arrives as four events.
        let a = actions(&[down("cmd"), down("t"), up("t"), up("cmd")]).unwrap();
        assert_eq!(
            a,
            vec![Action::Combo { mods: "SUPER".into(), key: "t".into() }]
        );
    }

    #[test]
    fn shifted_symbols_carry_their_own_shift() {
        let a = actions(&[down("+"), up("+")]).unwrap();
        assert_eq!(a, vec![Action::Combo { mods: "SHIFT".into(), key: "equal".into() }]);
        // and a combo keeps both: cmd+shift+[
        let a = actions(&[down("cmd"), down("shift"), down("["), up("["), up("shift"), up("cmd")])
            .unwrap();
        assert_eq!(
            a,
            vec![Action::Combo { mods: "SUPER SHIFT".into(), key: "bracketleft".into() }]
        );
    }

    #[test]
    fn text_and_keys_keep_their_order() {
        let a = actions(&[
            PlannedEvent::Unicode { text: "hey".into() },
            down("return"),
            up("return"),
        ])
        .unwrap();
        assert_eq!(
            a,
            vec![
                Action::Text("hey".into()),
                Action::Combo { mods: String::new(), key: "Return".into() }
            ]
        );
    }

    #[test]
    fn text_becomes_the_keys_that_type_it() {
        // The string that broke wtype: uppercase, digits, symbols.
        let keys = text_keys("Hi 1!_+?").unwrap();
        let pairs: Vec<(&str, &str)> = keys.iter().map(|(m, k)| (m.as_str(), k.as_str())).collect();
        assert_eq!(
            pairs,
            vec![
                ("SHIFT", "h"),
                ("", "i"),
                ("", "space"),
                ("", "1"),
                ("SHIFT", "1"),
                ("SHIFT", "minus"),
                ("SHIFT", "equal"),
                ("SHIFT", "slash"),
            ]
        );
    }

    #[test]
    fn every_printable_ascii_character_can_be_typed() {
        // A missing entry here would fail a real session on one character.
        let all: String = (0x20u8..=0x7e).map(char::from).collect();
        let keys = text_keys(&all).unwrap();
        assert_eq!(keys.len(), all.chars().count());
        // No key may be empty, and no modifier set may be unknown to Hyprland.
        for (mods, key) in &keys {
            assert!(!key.is_empty());
            for m in mods.split_whitespace() {
                assert!(["SUPER", "CTRL", "SHIFT", "ALT"].contains(&m), "{m}");
            }
        }
    }

    #[test]
    fn a_character_off_the_us_layout_is_refused_not_dropped() {
        let e = text_keys("café").unwrap_err();
        assert!(e.contains("cannot type 'é'"), "{e}");
        assert!(text_keys("~`-=[]\\;',./").unwrap().len() == 12);
    }

    #[test]
    fn named_keys_and_function_keys() {
        assert_eq!(keysym("pageup").unwrap().0, "Prior");
        assert_eq!(keysym("forwarddelete").unwrap().0, "Delete");
        assert_eq!(keysym("f12").unwrap().0, "F12");
        assert_eq!(keysym("a").unwrap().0, "a");
        assert!(keysym("notakey").is_none());
    }

    #[test]
    fn holding_a_key_across_commands_is_refused_with_a_reason() {
        let e = actions(&[down("ctrl")]).unwrap_err();
        assert!(e.contains("cannot hold ctrl"), "{e}");
    }

    #[test]
    fn a_click_is_refused_not_approximated() {
        let e = actions(&[PlannedEvent::MouseMove { x: 10.0, y: 20.0 }]).unwrap_err();
        assert!(e.contains("pointer backend"), "{e}");
    }
}

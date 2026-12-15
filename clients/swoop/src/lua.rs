//! Hyprland 0.5x drives its actions through a Lua API: `hyprctl dispatch`
//! evaluates one Lua expression that builds a dispatcher.
//!
//! The schema here is not guessed. `hl.dsp.send_shortcut` said `'mods' is
//! required` for a table, accepted `"CTRL"` and `"CTRL SHIFT"` as strings, and
//! took `window="class:name"`; `hl.dsp.focus({window="class:…"})` moved focus
//! to the named window. Those probes were run against a window that does not
//! exist, with an invalid keysym, so no input could reach any window.

/// A Lua string literal. Window classes come from the compositor and may
/// contain quotes or backslashes; an unescaped one would turn a selector into
/// a syntax error at best, and into a different expression at worst.
pub fn literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Focus a window. `selector` is `class:NAME` or `address:0x…`.
pub fn focus(selector: &str) -> String {
    format!("hl.dsp.focus({{window={}}})", literal(selector))
}

/// Send a shortcut to a window without focusing it.
pub fn send_shortcut(mods: &str, key: &str, selector: &str) -> String {
    format!(
        "hl.dsp.send_shortcut({{mods={}, key={}, window={}}})",
        literal(mods),
        literal(key),
        literal(selector)
    )
}

/// Type a run of key strokes into a window, still without focusing it.
///
/// `hyprctl dispatch` evaluates one expression and wraps it in
/// `return hl.dispatch(…)`, which accepts a Lua *function*. Inside such a
/// function each dispatcher must be passed to `hl.dispatch` explicitly: its
/// return value is otherwise discarded and nothing happens (verified — a
/// discarded `hl.dsp.send_shortcut` at a nonexistent window produced no
/// "window not found" warning, while the explicit form did).
pub fn type_keys(keys: &[(String, String)], selector: &str) -> String {
    let mut out = String::from("function()");
    for (mods, key) in keys {
        out.push_str(" hl.dispatch(");
        out.push_str(&send_shortcut(mods, key, selector));
        out.push(')');
    }
    out.push_str(" end");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_the_expressions_the_dispatcher_accepts() {
        assert_eq!(
            send_shortcut("SUPER", "t", "class:zen"),
            r#"hl.dsp.send_shortcut({mods="SUPER", key="t", window="class:zen"})"#
        );
        assert_eq!(focus("address:0x55"), r#"hl.dsp.focus({window="address:0x55"})"#);
    }

    #[test]
    fn a_string_becomes_one_dispatch_with_every_key() {
        let keys = [("SHIFT".to_string(), "h".to_string()), (String::new(), "i".to_string())];
        let expr = type_keys(&keys, "class:zen");
        assert_eq!(
            expr,
            concat!(
                "function()",
                r#" hl.dispatch(hl.dsp.send_shortcut({mods="SHIFT", key="h", window="class:zen"}))"#,
                r#" hl.dispatch(hl.dsp.send_shortcut({mods="", key="i", window="class:zen"}))"#,
                " end"
            )
        );
    }

    #[test]
    fn escapes_a_hostile_window_class() {
        // A class with a quote must not be able to close the string and add
        // another argument.
        let expr = send_shortcut("CTRL", "d", r#"class:evil", key="Return"#);
        assert!(expr.contains(r#"window="class:evil\", key=\"Return""#), "{expr}");
        assert_eq!(literal("a\\b"), r#""a\\b""#);
        assert_eq!(literal("line\nbreak"), r#""line\nbreak""#);
    }
}

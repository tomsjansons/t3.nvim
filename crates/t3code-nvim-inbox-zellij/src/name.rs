//! Notifier pane titles: `<glyph> [<machine>: ]<title> [<tag>]`, as the old board named its
//! chat panes. The `[tag]` at the end is how leftover panes are recognised.
use regex::Regex;
use std::sync::OnceLock;
use t3code_nvim_model::text::{clen, squash, take};
use t3code_nvim_signals::inbox::InboxEntry;

/// The longest title shown, in characters (longer ones end in `…`).
pub const TITLE_MAX: usize = 44;

/// A notifier pane's title.
pub fn pane_name(e: &InboxEntry) -> String {
    let glyph = e.state.style().glyph;
    let mut title = squash(&printable(&e.title));
    if title.is_empty() {
        title = "untitled".into();
    }
    if clen(&title) > TITLE_MAX {
        title = take(&title, TITLE_MAX - 1) + "…";
    }
    let machine = e.machine.as_deref().map(|m| format!("{}: ", squash(&printable(m)))).unwrap_or_default();
    format!("{glyph} {machine}{title} [{}]", e.tag)
}

/// Control characters as spaces.
fn printable(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// The `[tag]` at the end of a pane title, if it has one.
pub fn pane_tag(title: &str) -> Option<&str> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\[([0-9a-f]{8})\]\s*$").expect("a valid regex"));
    re.captures(title).and_then(|m| m.get(1)).map(|m| m.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use t3code_nvim_model::State;

    fn e(title: &str, state: State, machine: Option<&str>) -> InboxEntry {
        InboxEntry { title: title.into(), state, machine: machine.map(String::from), tag: "abcd1234".into() }
    }

    #[test]
    fn names_like_the_board() {
        assert_eq!(pane_name(&e("Fix  the\nbug", State::Running, None)), "● Fix the bug [abcd1234]");
        assert_eq!(pane_name(&e("Long", State::NeedsYou, Some("box"))), "◆ box: Long [abcd1234]");
        assert_eq!(pane_name(&e("", State::Done, None)), "✓ untitled [abcd1234]");
        let long = pane_name(&e(&"x".repeat(60), State::Failed, None));
        assert_eq!(long, format!("✗ {}… [abcd1234]", "x".repeat(43)));
    }

    #[test]
    fn tags_are_found_at_the_end() {
        assert_eq!(pane_tag("● Fix [abcd1234]"), Some("abcd1234"));
        assert_eq!(pane_tag("● Fix [abcd1234]  "), Some("abcd1234"));
        assert_eq!(pane_tag("[abcd1234] Fix"), None);
        assert_eq!(pane_tag("T3 inbox"), None);
        assert_eq!(pane_tag("x [ABCD1234]"), None);
    }

    proptest::proptest! {
        #[test]
        fn every_name_carries_its_tag(title in ".*", m in proptest::option::of(".*")) {
            let n = pane_name(&InboxEntry { title, state: State::Idle, machine: m, tag: "0123abcd".into() });
            proptest::prop_assert_eq!(pane_tag(&n), Some("0123abcd"));
            proptest::prop_assert!(!n.chars().any(char::is_control));
        }
    }
}

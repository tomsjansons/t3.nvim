//! The escape codes Zellij's attention tracker (its inbox) reads from a pane's terminal, built
//! from an [`Attention`]. Pure: strings in, strings out.
//!
//! - a turn start is `133;A`, `133;B`, `133;E;<label>`, `133;C` (prompt, command, running);
//! - a turn end is `133;D;0|1` (done or failed) then `133;A`;
//! - a notification is `777;notify;<title>;<body>`, with `;` and control characters blanked
//!   and each part cut to 200 characters;
//! - [`Attention::Bell`] and [`Attention::Clear`] have no escape code here (the bell is the
//!   caller's, which knows where its terminal is; clearing is `mark-pane-seen`, from outside).
//!
//! [`sequences`] gives the bodies (what goes between `ESC ]` and `BEL`), [`encode`] the full
//! escapes ready to write to a terminal.
//!
//! The hub sends these to each thread's notifier pane (`t3code-nvim notify-pane`), which writes them to
//! its own terminal: see [`crate`].
use t3code_nvim_model::text::take;
use t3code_nvim_signals::Attention;

/// The longest title or body a notification carries, in characters.
pub const MAX_PART: usize = 200;

/// `;` and control characters (which would end the sequence or the field) become spaces, and
/// the text is cut to [`MAX_PART`] characters.
pub fn clean(s: &str) -> String {
    let s: String =
        s.chars().map(|ch| if ch == ';' || (ch as u32) < 0x20 || ch == '\u{7f}' { ' ' } else { ch }).collect();
    take(&s, MAX_PART)
}

/// A turn label for `133;E`: `;` would end the field, so it becomes `,`; control characters
/// become spaces; cut to [`MAX_PART`] characters.
fn label(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|ch| {
            if ch == ';' {
                ','
            } else if (ch as u32) < 0x20 || ch == '\u{7f}' {
                ' '
            } else {
                ch
            }
        })
        .collect();
    take(&s, MAX_PART)
}

/// The OSC bodies for one attention, in order.
pub fn sequences(a: &Attention) -> Vec<String> {
    match a {
        Attention::TurnStart { label: l } => {
            vec!["133;A".into(), "133;B".into(), format!("133;E;{}", label(l)), "133;C".into()]
        }
        Attention::TurnEnd { ok } => vec![format!("133;D;{}", if *ok { 0 } else { 1 }), "133;A".into()],
        Attention::NeedsYou { title, body } => vec![format!("777;notify;{};{}", clean(title), clean(body))],
        Attention::Bell | Attention::Clear => vec![],
    }
}

/// An OSC body as the escape to write: `ESC ] body BEL`.
pub fn wrap(body: &str) -> String {
    format!("\x1b]{body}\x07")
}

/// The full escapes for one attention, in order (the hub's OSC encoder).
pub fn encode(a: &Attention) -> Vec<String> {
    sequences(a).iter().map(|s| wrap(s)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn turn_start_marks_prompt_command_and_running() {
        let a = Attention::TurnStart { label: "t3: fix; it".into() };
        assert_eq!(sequences(&a), ["133;A", "133;B", "133;E;t3: fix, it", "133;C"]);
    }

    #[test]
    fn turn_end_is_done_or_failed_then_a_prompt() {
        assert_eq!(sequences(&Attention::TurnEnd { ok: true }), ["133;D;0", "133;A"]);
        assert_eq!(sequences(&Attention::TurnEnd { ok: false }), ["133;D;1", "133;A"]);
    }

    #[test]
    fn notify_blanks_separators_and_controls() {
        let a = Attention::NeedsYou { title: "T3: a;b".into(), body: "line\nnext\x07".into() };
        assert_eq!(sequences(&a), ["777;notify;T3: a b;line next "]);
    }

    #[test]
    fn notify_parts_are_cut() {
        let a = Attention::NeedsYou { title: "x".repeat(300), body: "é".repeat(300) };
        let s = &sequences(&a)[0];
        assert_eq!(s, &format!("777;notify;{};{}", "x".repeat(200), "é".repeat(200)));
    }

    #[test]
    fn labels_are_cut() {
        let a = Attention::TurnStart { label: "y".repeat(500) };
        assert_eq!(sequences(&a)[2], format!("133;E;{}", "y".repeat(200)));
    }

    #[test]
    fn bell_and_clear_have_no_escape() {
        assert!(encode(&Attention::Bell).is_empty());
        assert!(encode(&Attention::Clear).is_empty());
    }

    #[test]
    fn encode_wraps_each_body() {
        assert_eq!(encode(&Attention::TurnEnd { ok: true }), ["\x1b]133;D;0\x07", "\x1b]133;A\x07"]);
    }

    proptest! {
        /// Whatever the text, each escape is `ESC ]`, printable body, `BEL`: nothing in the
        /// title, body or label can end it early or inject another sequence.
        #[test]
        fn escapes_carry_no_stray_controls(title in ".*", body in ".*", l in ".*", ok: bool) {
            for a in [Attention::NeedsYou { title: title.clone(), body: body.clone() },
                      Attention::TurnStart { label: l.clone() }, Attention::TurnEnd { ok }] {
                for e in encode(&a) {
                    let inner = &e[2..e.len() - 1];
                    prop_assert!(e.starts_with("\x1b]") && e.ends_with('\x07'));
                    prop_assert!(!inner.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}'), "{:?}", e);
                }
                if let Attention::NeedsYou { .. } = a {
                    let s = &sequences(&a)[0];
                    prop_assert_eq!(s.matches(';').count(), 3);
                }
            }
        }
    }
}

//! Session names: `t3@<machine>-<tag>` (§9.6), sanitized.
//!
//! Zellij 0.46.1 refuses only `/` in a session name, but the name also becomes a socket file
//! (`$XDG_RUNTIME_DIR/zellij/<version>/<name>`, whose path must fit in 108 bytes) and t3code-nvim's own
//! file names (`<session>.kdl`, `<session>.sh`). So t3code-nvim keeps to `[A-Za-z0-9._@-]`, replaces
//! anything else with `-` (runs collapse to one), and caps the whole name at
//! [`MAX_SESSION_NAME`] bytes by shortening the machine part; the tag (which makes it unique
//! per thread) is always kept whole.

/// The longest session name t3code-nvim makes.
pub const MAX_SESSION_NAME: usize = 48;

fn allowed(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '-')
}

/// `s` with every character outside `[A-Za-z0-9._@-]` replaced by `-`, runs of `-` and of `.`
/// collapsed, and leading/trailing `-` and `.` trimmed (no hidden files, no `..`).
pub fn sanitize(s: &str) -> String {
    collapse(s, usize::MAX).trim_matches(['-', '.']).to_string()
}

/// Disallowed characters as `-`, runs of `-` and of `.` collapsed to one; at most `max` chars read.
fn collapse(s: &str, max: usize) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().take(max) {
        let c = if allowed(c) { c } else { '-' };
        if (c == '-' || c == '.') && out.ends_with(c) {
            continue;
        }
        out.push(c);
    }
    out
}

/// The session for a thread: `<prefix><machine>-<tag>`, e.g. `t3@devinator-1a2b3c4d`.
/// `prefix` is `t3@` for real sessions (tests use `t3nt-`); it goes through
/// [`normalize_prefix`], so every name starts with exactly `normalize_prefix(prefix)`.
pub fn session_name(prefix: &str, machine: &str, tag: &str) -> String {
    let prefix = normalize_prefix(prefix);
    let tag = {
        let t = sanitize(tag);
        if t.is_empty() {
            "x".to_string()
        } else {
            t
        }
    };
    // room left for the machine: prefix + machine + "-" + tag
    let room = MAX_SESSION_NAME.saturating_sub(prefix.len() + 1 + tag.len());
    let mut machine = sanitize(machine);
    if machine.is_empty() {
        machine = "machine".into();
    }
    let machine: String = machine.chars().take(room).collect::<String>().trim_end_matches(['-', '.']).to_string();
    let mut name = if machine.is_empty() { format!("{prefix}{tag}") } else { format!("{prefix}{machine}-{tag}") };
    name.truncate(MAX_SESSION_NAME);
    name
}

/// The longest prefix kept.
pub const MAX_PREFIX: usize = 16;

/// A session name prefix as t3code-nvim uses it, for naming and for every filter: sanitized like
/// [`sanitize`] but keeping its trailing separator (`t3@`, `t3nt-`), at most [`MAX_PREFIX`]
/// characters, and `t3@` when nothing is left. Idempotent.
pub fn normalize_prefix(p: &str) -> String {
    let n = collapse(p, MAX_PREFIX).trim_start_matches(['-', '.']).to_string();
    if n.is_empty() {
        crate::config::DEFAULT_PREFIX.into()
    } else {
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn names() {
        assert_eq!(session_name("t3@", "devinator", "1a2b3c4d"), "t3@devinator-1a2b3c4d");
        assert_eq!(session_name("t3@", "Toms ROG/cachy", "1a2b3c4d"), "t3@Toms-ROG-cachy-1a2b3c4d");
        assert_eq!(session_name("t3nt-", "box", "deadbeef"), "t3nt-box-deadbeef");
        assert_eq!(session_name("", "box", "deadbeef"), "t3@box-deadbeef");
        assert_eq!(session_name("t3@", "", "deadbeef"), "t3@machine-deadbeef");
        assert_eq!(session_name("t3@", "ü/ü", "deadbeef"), "t3@machine-deadbeef");
        let long = session_name("t3@", &"m".repeat(100), "deadbeef");
        assert_eq!(long.len(), MAX_SESSION_NAME);
        assert!(long.ends_with("-deadbeef"), "{long}");
    }

    #[test]
    fn sanitizing() {
        assert_eq!(sanitize("a b//c"), "a-b-c");
        assert_eq!(sanitize("..hidden"), "hidden");
        assert_eq!(sanitize("a..b"), "a.b");
        assert_eq!(sanitize("--x--"), "x");
        assert_eq!(sanitize("ok_name.1@x"), "ok_name.1@x");
    }

    #[test]
    fn prefixes() {
        assert_eq!(normalize_prefix("t3@"), "t3@");
        assert_eq!(normalize_prefix("t3nt-123-"), "t3nt-123-");
        assert_eq!(normalize_prefix("my prefix/with stuff"), "my-prefix-with-s");
        assert_eq!(normalize_prefix("--"), "t3@");
        let odd = "  ünïcode  very long prefix!! ";
        let p = normalize_prefix(odd);
        assert!(session_name(odd, "box", "deadbeef").starts_with(&p), "{p}");
    }

    proptest! {
        #[test]
        fn names_start_with_the_normalized_prefix(prefix in ".{0,30}", machine in ".{0,40}") {
            let p = normalize_prefix(&prefix);
            prop_assert_eq!(normalize_prefix(&p), p.clone(), "idempotent");
            prop_assert!(session_name(&prefix, &machine, "deadbeef").starts_with(&p));
            prop_assert!(session_name(&p, &machine, "deadbeef") == session_name(&prefix, &machine, "deadbeef"));
        }

        #[test]
        fn names_are_safe_and_keep_the_tag(prefix in ".{0,20}", machine in ".{0,80}", tag in "[0-9a-f]{8}") {
            let n = session_name(&prefix, &machine, &tag);
            prop_assert!(n.len() <= MAX_SESSION_NAME);
            prop_assert!(!n.is_empty());
            prop_assert!(n.chars().all(allowed), "{n}");
            prop_assert!(!n.contains('/') && !n.contains(".."));
            prop_assert!(!n.starts_with('.') && !n.starts_with('-'));
            prop_assert!(n.ends_with(&tag), "{n}");
        }

        #[test]
        fn sanitize_is_idempotent(s in ".{0,60}") {
            let once = sanitize(&s);
            prop_assert_eq!(sanitize(&once), once.clone());
        }
    }
}

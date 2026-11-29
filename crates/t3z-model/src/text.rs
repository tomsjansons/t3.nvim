//! Plain-text helpers and ANSI colour.

/// Dim (SGR 2).
pub const DIM: &str = "2";
/// Bold (SGR 1).
pub const BOLD: &str = "1";

/// `s` wrapped in an SGR colour `code`, reset afterwards.
pub fn c(code: &str, s: &str) -> String {
    format!("\x1b[{code}m{s}\x1b[0m")
}

/// Length in chars.
pub fn clen(s: &str) -> usize {
    s.chars().count()
}

/// The first `n` chars.
pub fn take(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Whitespace runs (newlines too) collapsed to single spaces, trimmed.
pub fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One line of at most `n` chars, ending in `…` when cut.
pub fn one_line(s: &str, n: usize) -> String {
    let s = squash(s);
    if clen(&s) <= n {
        s
    } else {
        take(&s, n.saturating_sub(1)) + "…"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines() {
        assert_eq!(one_line("a\n  b", 10), "a b");
        assert_eq!(one_line("abcdef", 4), "abc…");
        assert_eq!(one_line("äöü", 3), "äöü");
    }
}

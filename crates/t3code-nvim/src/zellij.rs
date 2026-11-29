//! The few Zellij CLI calls `t3code-nvim up` makes (the inbox's own live in `t3code-nvim-inbox-zellij`).
use std::process::{Command, Stdio};

/// Running inside a Zellij pane.
pub fn in_zellij() -> bool {
    std::env::var("ZELLIJ").map(|v| !v.is_empty()).unwrap_or(false)
}

/// `zellij <args>`: its trimmed stdout (empty when it fails to run).
pub fn zj<S: AsRef<str>>(args: &[S]) -> String {
    Command::new("zellij")
        .args(args.iter().map(|a| a.as_ref()))
        .stdin(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// The oldest Zellij whose attention tracker, `events`, `run --stacked --tab-id` and
/// `mark-pane-seen` the inbox relies on (rev 3 I2).
pub const MIN_VERSION: (u64, u64, u64) = (0, 46, 1);

/// `zellij --version` output (`zellij 0.46.1`) as a version triple.
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let v = s.split_whitespace().find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let mut it = v.split(|c: char| !c.is_ascii_digit()).map(|p| p.parse::<u64>().ok());
    Some((it.next()??, it.next()??, it.next().flatten().unwrap_or(0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version("zellij 0.46.1"), Some((0, 46, 1)));
        assert_eq!(parse_version("zellij 0.47.0-rc1\n"), Some((0, 47, 0)));
        assert_eq!(parse_version("zellij 1.0"), Some((1, 0, 0)));
        assert_eq!(parse_version(""), None);
        assert!(parse_version("zellij 0.46.0").unwrap() < MIN_VERSION);
        assert!(parse_version("zellij 0.46.2").unwrap() >= MIN_VERSION);
    }
}

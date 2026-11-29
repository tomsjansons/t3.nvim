//! A session's Zellij config: yours, with `default_shell` pointing at the session's wrapper.
//!
//! Zellij reads the first top-level `default_shell` it finds, so yours is taken out rather
//! than overridden. Only top-level nodes are touched: a `default_shell` inside a block (a
//! layout's, a keybinding's) is left alone. Everything else (keybindings, themes, plugins,
//! options) is copied as it is, so the session looks and behaves like your others.

/// The config text for a session: `user` (your config's text, or `None` for none) without its
/// top-level `default_shell`, a header naming the session, and `default_shell "<shell>"`.
pub fn session_config(user: Option<&str>, shell: &str, session: &str, key: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "// t3z terminal session {session} for {key}: your Zellij config with default_shell\n\
         // replaced, regenerated on every `t3z term-session` (edits are lost).\n"
    ));
    match user {
        Some(text) => {
            out.push_str(&strip_top_level(text, "default_shell"));
            if !out.ends_with('\n') {
                out.push('\n');
            }
        }
        None => out.push_str("// (no Zellij config found: Zellij's defaults)\n"),
    }
    out.push_str(&format!("default_shell {}\n", string(shell)));
    out
}

/// A KDL string literal.
pub fn string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `text` without its top-level nodes named `node` (each such node's line, and its block if it
/// opens one). Braces inside strings and comments don't count towards the nesting.
pub fn strip_top_level(text: &str, node: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth: i64 = 0;
    let mut in_block_comment = 0u32;
    let mut skip_until_depth: Option<i64> = None;
    for line in text.split_inclusive('\n') {
        let start_depth = depth;
        let trimmed = line.trim_start();
        let named = start_depth == 0
            && in_block_comment == 0
            && skip_until_depth.is_none()
            && trimmed.strip_prefix(node).is_some_and(|rest| rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace() || c == '{' || c == ';'));
        depth += brace_delta(line, &mut in_block_comment);
        if named {
            if depth > start_depth {
                skip_until_depth = Some(start_depth);
            }
            continue;
        }
        if let Some(d) = skip_until_depth {
            if depth <= d {
                skip_until_depth = None;
            }
            continue;
        }
        out.push_str(line);
    }
    out
}

/// How a line changes the brace depth, ignoring strings (`"…"`, raw `r#"…"#` treated as
/// plain strings) and comments (`//`, `/* … */`, which may span lines).
fn brace_delta(line: &str, in_block_comment: &mut u32) -> i64 {
    let b = line.as_bytes();
    let (mut i, mut d, mut in_str) = (0, 0i64, false);
    while i < b.len() {
        let c = b[i];
        let next = b.get(i + 1).copied();
        if *in_block_comment > 0 {
            if c == b'*' && next == Some(b'/') {
                *in_block_comment -= 1;
                i += 1;
            } else if c == b'/' && next == Some(b'*') {
                *in_block_comment += 1;
                i += 1;
            }
        } else if in_str {
            if c == b'\\' {
                i += 1;
            } else if c == b'"' {
                in_str = false;
            }
        } else {
            match (c, next) {
                (b'/', Some(b'/')) => break,
                (b'/', Some(b'*')) => {
                    *in_block_comment += 1;
                    i += 1;
                }
                (b'"', _) => in_str = true,
                (b'{', _) => d += 1,
                (b'}', _) => d -= 1,
                _ => {}
            }
        }
        i += 1;
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_the_top_level_default_shell() {
        let user = "default_shell \"zsh\"\nkeybinds {\n    normal {\n        bind \"Alt 1\" { GoToTab 1; }\n    }\n}\ntheme \"x\"\n";
        let c = session_config(Some(user), "/c/t3@box-1.sh", "t3@box-1", "L:t1");
        assert!(!c.contains("default_shell \"zsh\""), "{c}");
        assert!(c.contains("keybinds {\n    normal {\n        bind \"Alt 1\" { GoToTab 1; }\n    }\n}\ntheme \"x\"\n"), "{c}");
        assert!(c.ends_with("default_shell \"/c/t3@box-1.sh\"\n"), "{c}");
        assert_eq!(c.matches("default_shell \"").count(), 1);
    }

    #[test]
    fn nested_and_commented_ones_stay() {
        let user = "layout {\n    default_shell \"fish\"\n}\n// default_shell \"bash\"\n/* {\n*/\ndefault_shell \"zsh\"\n";
        let s = strip_top_level(user, "default_shell");
        assert_eq!(s, "layout {\n    default_shell \"fish\"\n}\n// default_shell \"bash\"\n/* {\n*/\n");
    }

    #[test]
    fn braces_in_strings_dont_count() {
        let user = "a \"{\"\ndefault_shell \"zsh\"\nb \"}\" { c; }\n";
        assert_eq!(strip_top_level(user, "default_shell"), "a \"{\"\nb \"}\" { c; }\n");
    }

    #[test]
    fn a_default_shell_block_goes_whole() {
        let user = "default_shell \"x\" {\n  y\n}\nkeep 1\n";
        assert_eq!(strip_top_level(user, "default_shell"), "keep 1\n");
        // a longer node name is a different node
        assert_eq!(strip_top_level("default_shell_x 1\n", "default_shell"), "default_shell_x 1\n");
    }

    #[test]
    fn no_user_config() {
        let c = session_config(None, "/s \"q\".sh", "t3@x-1", "L:t");
        assert!(c.ends_with("default_shell \"/s \\\"q\\\".sh\"\n"), "{c}");
    }

    #[test]
    fn the_real_shape_of_a_config_survives() {
        // the user's config without default_shell is copied byte for byte
        let user = "default_shell \"zsh\"\n\nkeybinds clear-defaults=true {\n    normal {\n        bind \"Alt q\" {\n            LaunchOrFocusPlugin \"zellij:session-manager\" {\n                floating true\n            }\n            SwitchToMode \"normal\"\n        }\n    }\n}\n";
        let s = strip_top_level(user, "default_shell");
        assert_eq!(s, &user["default_shell \"zsh\"\n".len()..]);
    }
}

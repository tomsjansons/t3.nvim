//! A session's Zellij config: yours, with `default_shell` pointing at the session's wrapper.
//!
//! Zellij reads the first top-level `default_shell` it finds, so yours is taken out rather
//! than overridden. Only top-level nodes are touched: a `default_shell` inside a block (a
//! layout's, a keybinding's) is left alone. Everything else (keybindings, themes, plugins,
//! options) is copied as it is, so the session looks and behaves like your others.
//!
//! The scanner knows enough KDL to find node boundaries: strings (`"…"`, which may span
//! lines, with `\` escapes), raw strings (`r"…"`, `r#"…"#`), comments (`//`, nested `/* */`,
//! `/-` slashdash), `;` between nodes on one line, `\` line continuations, and a leading BOM.

/// The config text for a session: `user` (your config's text, or `None` for none) without its
/// top-level `default_shell`, a header naming the session, and `default_shell "<shell>"`.
pub fn session_config(user: Option<&str>, shell: &str, session: &str, key: &str) -> String {
    let mut out = String::new();
    let line = |s: &str| s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>();
    out.push_str(&format!(
        "// t3code-nvim terminal session {} for {}: your Zellij config with default_shell\n\
         // replaced, regenerated on every `t3code-nvim term-session` (edits are lost).\n",
        line(session),
        line(key)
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

/// `text` without its top-level nodes named `node` (each with its arguments and block).
pub fn strip_top_level(text: &str, node: &str) -> String {
    scan(text, node, true).0
}

/// How many top-level nodes named `node` `text` has.
pub fn count_top_level(text: &str, node: &str) -> usize {
    scan(text, node, false).1
}

fn ident_char(c: char) -> bool {
    !(c.is_whitespace() || "{}()[]/\\\"#;=<>,".contains(c))
}

/// The scanner: the text with matching top-level nodes removed (when `strip`), and how many
/// there were.
fn scan(text: &str, node: &str, strip: bool) -> (String, usize) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let c: Vec<char> = text.chars().collect();
    let name: Vec<char> = node.chars().collect();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut depth, mut found) = (0usize, 0i64, 0usize);
    let mut at_start = true; // the next token at depth 0 starts a node
    let mut skipping = false; // inside a node being removed
    let mut skip_depth = 0i64;
    let mut continued = false; // a `\` continues the node on the next line
    let mut slashdash = false; // `/-`: the next node is a comment
    let emit = |out: &mut String, skipping: bool, s: &[char]| {
        if !skipping {
            out.extend(s.iter());
        }
    };
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        // comments
        if ch == '/' && next == Some('/') {
            let end = c[i..].iter().position(|&x| x == '\n').map(|p| i + p).unwrap_or(c.len());
            emit(&mut out, skipping, &c[i..end]);
            i = end;
            continue;
        }
        if ch == '/' && next == Some('*') {
            let (mut j, mut nest) = (i + 2, 1);
            while j < c.len() && nest > 0 {
                if c[j] == '/' && c.get(j + 1) == Some(&'*') {
                    nest += 1;
                    j += 2;
                } else if c[j] == '*' && c.get(j + 1) == Some(&'/') {
                    nest -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            emit(&mut out, skipping, &c[i..j]);
            i = j;
            continue;
        }
        if ch == '/' && next == Some('-') {
            if depth == 0 && at_start {
                slashdash = true;
            }
            emit(&mut out, skipping, &c[i..i + 2]);
            i += 2;
            continue;
        }
        // a node starting at the top level
        if depth == 0 && at_start && !ch.is_whitespace() && ch != ';' {
            at_start = false;
            let named = c[i..].starts_with(&name) && c.get(i + name.len()).is_none_or(|&x| !ident_char(x));
            if named && !std::mem::take(&mut slashdash) {
                found += 1;
                if strip {
                    skipping = true;
                    skip_depth = depth;
                    // drop the indentation before it
                    while out.ends_with([' ', '\t']) {
                        out.pop();
                    }
                }
            }
            slashdash = false;
        }
        // strings
        let raw = ch == 'r' && matches!(next, Some('"') | Some('#')) && (i == 0 || !ident_char(c[i - 1]));
        if raw {
            let hashes = c[i + 1..].iter().take_while(|&&x| x == '#').count();
            if c.get(i + 1 + hashes) == Some(&'"') {
                let close: Vec<char> = std::iter::once('"').chain(std::iter::repeat_n('#', hashes)).collect();
                let body = i + 2 + hashes;
                let end =
                    (body..c.len()).find(|&j| c[j..].starts_with(&close)).map(|j| j + close.len()).unwrap_or(c.len());
                emit(&mut out, skipping, &c[i..end]);
                i = end;
                continue;
            }
        }
        if ch == '"' {
            let mut j = i + 1;
            while j < c.len() && c[j] != '"' {
                j += if c[j] == '\\' { 2 } else { 1 };
            }
            let end = (j + 1).min(c.len());
            emit(&mut out, skipping, &c[i..end]);
            i = end;
            continue;
        }
        match ch {
            '{' => depth += 1,
            '}' => depth -= 1,
            '\\' if depth == 0 => continued = true,
            _ => {}
        }
        let ends_node = depth == 0 && (ch == ';' || (ch == '\n' && !std::mem::take(&mut continued)));
        if ends_node {
            at_start = true;
            if skipping && depth <= skip_depth {
                skipping = false;
                // the removed node's line goes with it
                if ch == ';' || out.is_empty() || out.ends_with('\n') {
                    i += 1;
                    continue;
                }
            }
        }
        emit(&mut out, skipping, &c[i..i + 1]);
        i += 1;
    }
    (out, found)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DS: &str = "default_shell";

    #[test]
    fn replaces_the_top_level_default_shell() {
        let user = "default_shell \"zsh\"\nkeybinds {\n    normal {\n        bind \"Alt 1\" { GoToTab 1; }\n    }\n}\ntheme \"x\"\n";
        let c = session_config(Some(user), "/c/t3@box-1.sh", "t3@box-1", "L:t1");
        assert!(!c.contains("default_shell \"zsh\""), "{c}");
        assert!(
            c.contains("keybinds {\n    normal {\n        bind \"Alt 1\" { GoToTab 1; }\n    }\n}\ntheme \"x\"\n"),
            "{c}"
        );
        assert!(c.ends_with("default_shell \"/c/t3@box-1.sh\"\n"), "{c}");
        assert_eq!(count_top_level(&c, DS), 1);
    }

    #[test]
    fn nested_and_commented_ones_stay() {
        let user = "layout {\n    default_shell \"fish\"\n}\n// default_shell \"bash\"\n/* {\n*/\n/-default_shell \"x\"\ndefault_shell \"zsh\"\n";
        let s = strip_top_level(user, DS);
        assert_eq!(
            s,
            "layout {\n    default_shell \"fish\"\n}\n// default_shell \"bash\"\n/* {\n*/\n/-default_shell \"x\"\n"
        );
        assert_eq!(count_top_level(user, DS), 1, "slashdashed and nested ones don't count");
    }

    #[test]
    fn braces_in_strings_dont_count() {
        let user = "a \"{\"\ndefault_shell \"zsh\"\nb \"}\" { c; }\n";
        assert_eq!(strip_top_level(user, DS), "a \"{\"\nb \"}\" { c; }\n");
    }

    #[test]
    fn strings_spanning_lines_and_raw_strings() {
        let user = "a \"line one\ndefault_shell \\\"no\\\" {\"\nb r#\"x \" { default_shell\"#\ndefault_shell r\"/bin/zsh\"\nc 1\n";
        let s = strip_top_level(user, DS);
        assert_eq!(s, "a \"line one\ndefault_shell \\\"no\\\" {\"\nb r#\"x \" { default_shell\"#\nc 1\n");
    }

    #[test]
    fn semicolons_continuations_and_a_bom() {
        assert_eq!(strip_top_level("a 1; default_shell \"z\"; b 2\n", DS), "a 1; b 2\n");
        assert_eq!(strip_top_level("default_shell \\\n  \"zsh\"\nkeep 1\n", DS), "keep 1\n");
        assert_eq!(strip_top_level("\u{feff}default_shell \"z\"\nkeep 1\n", DS), "keep 1\n");
        assert_eq!(strip_top_level("  default_shell \"z\"\nkeep 1\n", DS), "keep 1\n");
    }

    #[test]
    fn a_default_shell_block_goes_whole() {
        let user = "default_shell \"x\" {\n  y\n}\nkeep 1\n";
        assert_eq!(strip_top_level(user, DS), "keep 1\n");
        // a longer node name is a different node
        assert_eq!(strip_top_level("default_shell_x 1\n", DS), "default_shell_x 1\n");
    }

    #[test]
    fn no_user_config_and_odd_names() {
        let c = session_config(None, "/s \"q\".sh", "t3@x-1", "L:t\nx");
        assert!(c.ends_with("default_shell \"/s \\\"q\\\".sh\"\n"), "{c}");
        assert!(
            c.starts_with("// t3code-nvim terminal session t3@x-1 for L:t x:"),
            "the key stays in its comment: {c}"
        );
    }

    #[test]
    fn the_real_shape_of_a_config_survives() {
        let user = "default_shell \"zsh\"\n\nkeybinds clear-defaults=true {\n    normal {\n        bind \"Alt q\" {\n            LaunchOrFocusPlugin \"zellij:session-manager\" {\n                floating true\n            }\n            SwitchToMode \"normal\"\n        }\n    }\n}\n";
        let s = strip_top_level(user, DS);
        assert_eq!(s, &user["default_shell \"zsh\"\n".len()..]);
    }

    #[test]
    fn copies_whatever_it_doesnt_strip() {
        // text with no default_shell comes back byte for byte, odd or not
        for t in ["", "a", "a {\n b \"c\n\" }\n", "x r#\"\"#\n", "unterminated \"string\n", "}}{{", "/* open"] {
            assert_eq!(strip_top_level(t, DS), t, "{t:?}");
        }
    }
}

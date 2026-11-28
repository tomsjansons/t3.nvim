//! Transcript items as text: ANSI for the plain terminal view, markdown for the Neovim one.
use crate::util::*;
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

fn tool_name_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r#""toolName":\s*"([^"]+)""#)
}

pub fn is_ask(typ: &str) -> bool {
    matches!(typ, "user_input_request" | "secret_request" | "link_request")
}

pub fn is_final(it: &Value) -> bool {
    !matches!(it.st("status"), "running" | "pending" | "in_progress" | "streaming")
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

// ── plain terminal view ────────────────────────────────────────────────────
fn style_md(line: &str) -> String {
    static B: OnceLock<Regex> = OnceLock::new();
    static T: OnceLock<Regex> = OnceLock::new();
    if line.starts_with('#') {
        return c(BOLD, line.trim_start_matches(['#', ' ']));
    }
    let line = re(&B, r"\*\*(.+?)\*\*").replace_all(line, |m: &regex::Captures| c(BOLD, &m[1]));
    re(&T, r"`([^`]+)`").replace_all(&line, |m: &regex::Captures| c("38;5;180", &m[1])).into_owned()
}

fn wrap(text: &str, indent: &str) -> String {
    let w = width().saturating_sub(clen(indent) + 1).max(1);
    let mut out = vec![];
    let mut in_code = false;
    let lines: Vec<&str> = if text.is_empty() { vec![""] } else { text.lines().collect() };
    for line in lines {
        if line.trim().starts_with("```") {
            in_code = !in_code;
            out.push(format!("{indent}{}", c(DIM, line)));
        } else if in_code {
            out.push(format!("{indent}{}", c("38;5;250", line)));
        } else if clen(line) <= w {
            out.push(format!("{indent}{}", style_md(line)));
        } else {
            let l = line.trim_start();
            let sub = if l.starts_with("- ") || l.starts_with("* ") { "  " } else { "" };
            let opts = textwrap::Options::new(w).subsequent_indent(sub);
            for s in textwrap::wrap(line, opts) {
                out.push(format!("{indent}{}", style_md(&s)));
            }
        }
    }
    out.join("\n")
}

pub fn render_item(it: &Value, verbose: bool) -> Option<String> {
    let (typ, st, text) = (it.st("type"), it.st("status"), it.st("text"));
    let more = if it.b("textTruncated") { c(DIM, " …(cut, /open for the rest)") } else { String::new() };
    let title = it.s("title");
    Some(match typ {
        "user_message" => format!("\n{}\n{}{more}", c("38;5;75;1", "› you"), wrap(text, "  ")),
        "assistant_message" => format!("\n{}{more}", wrap(text, "  ")),
        "reasoning" => {
            if !verbose {
                return None;
            }
            c(DIM, &format!("  · {}", one_line(if text.is_empty() { title.unwrap_or("thinking") } else { text }, 0)))
        }
        "command_execution" => {
            let mark = if st == "failed" { c("38;5;160", "✗") } else { c(DIM, "$") };
            let cmd = if text.is_empty() { "" } else { first_line(text.strip_prefix("$ ").unwrap_or(text)) };
            format!("  {mark} {}", c(DIM, &one_line(cmd, 0)))
        }
        "file_change" => {
            let s = if text.is_empty() { "" } else { title.unwrap_or_else(|| first_line(text)) };
            format!("  {}{}", c("38;5;179", "✎ "), c(DIM, &one_line(s, 0)))
        }
        "web_search" => format!("  {}", c(DIM, &format!("⌕ {}", one_line(title.unwrap_or(text), 0)))),
        "dynamic_tool" | "mcp_tool_call" => {
            let mut name = title.map(String::from);
            if name.is_none() && text.trim_start().starts_with('{') {
                name = serde_json::from_str::<Value>(text)
                    .ok()
                    .and_then(|v| v.s("toolName").map(String::from))
                    .or_else(|| tool_name_re().captures(text).map(|m| m[1].to_string()));
            }
            let n = name.unwrap_or_else(|| if text.is_empty() { typ.to_string() } else { text.to_string() });
            format!("  {}", c(DIM, &format!("⚙ {}", one_line(n.strip_prefix("mcp__t3-code__").unwrap_or(&n), 0))))
        }
        "subagent" => format!(
            "  {}{}",
            c("38;5;141", "⇢ "),
            c(DIM, &one_line(title.unwrap_or(if text.is_empty() { "subagent" } else { text }), 0))
        ),
        "error" => format!("  {}", c("38;5;160", &format!("✗ {}", one_line(&format!("{}: {text}", title.unwrap_or("error")), 300)))),
        "system_notice" => format!("  {}", c("38;5;179", &format!("! {}", one_line(title.unwrap_or(text), 0)))),
        t if is_ask(t) => {
            let open = st == "running" || st == "pending";
            let head = format!("◆ the agent is asking you{}", if open { " — /answer to reply" } else { " (answered)" });
            format!("\n{}\n{}", c("38;5;208;1", &head), wrap(title.unwrap_or(text), "  "))
        }
        "compaction" => c(DIM, "  ⋯ context compacted"),
        _ => return None,
    })
}

// ── Neovim view ────────────────────────────────────────────────────────────
fn first(s: &str) -> String {
    take(&squash(s.split('\n').next().unwrap_or("")), 200)
}

/// A transcript item as markdown, for the Neovim view.
pub fn render_md(it: &Value, verbose: bool) -> Option<String> {
    let (typ, st) = (it.st("type"), it.st("status"));
    let text = it.st("text").trim_end();
    let title = it.s("title");
    let cut = if it.b("textTruncated") { "\n\n*(cut here; `:T3Open` for the rest)*" } else { "" };
    Some(match typ {
        "user_message" => format!("## › you\n\n{text}{cut}\n"),
        "assistant_message" => format!("{text}{cut}\n"),
        "reasoning" => {
            if !verbose {
                return None;
            }
            format!("> *thinking:* {}", first(if text.is_empty() { title.unwrap_or("") } else { text }))
        }
        "command_execution" => {
            let mark = if st == "failed" { "✗" } else { "$" };
            format!("- {mark} `{}`", first(text.strip_prefix("$ ").unwrap_or(text)).replace('`', "'"))
        }
        "file_change" => format!("- ✎ `{}`", first(title.unwrap_or(text))),
        "web_search" => format!("- ⌕ {}", first(title.unwrap_or(text))),
        "dynamic_tool" | "mcp_tool_call" => {
            let name = match title {
                Some(t) => t.to_string(),
                None => match tool_name_re().captures(text) {
                    Some(m) => m[1].to_string(),
                    None => {
                        let f = first(text);
                        if f.is_empty() { typ.to_string() } else { f }
                    }
                },
            };
            format!("- ⚙ `{}`", name.strip_prefix("mcp__t3-code__").unwrap_or(&name))
        }
        "subagent" => format!("- ⇢ {}", first(title.unwrap_or(if text.is_empty() { "subagent" } else { text }))),
        "error" => format!("> [!CAUTION]\n> **{}**: {}\n", title.unwrap_or("error"), first(text)),
        "system_notice" => format!("> [!NOTE]\n> {}\n", first(title.unwrap_or(text))),
        t if is_ask(t) => {
            let open = st == "running" || st == "pending";
            let head = format!("the agent is asking you{}", if open { " (`:T3Answer`)" } else { " (answered)" });
            format!("> [!IMPORTANT]\n> **◆ {head}**\n> {}\n", first(title.unwrap_or(text)))
        }
        "compaction" => "*⋯ context compacted*".to_string(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn md_items() {
        assert_eq!(render_md(&json!({"type": "user_message", "text": "hi\n"}), false).unwrap(), "## › you\n\nhi\n");
        assert_eq!(
            render_md(&json!({"type": "command_execution", "text": "$ ls `x`\nmore"}), false).unwrap(),
            "- $ `ls 'x'`"
        );
        assert_eq!(
            render_md(&json!({"type": "mcp_tool_call", "text": "{\"toolName\": \"mcp__t3-code__t3_thread_read\"}"}), false).unwrap(),
            "- ⚙ `t3_thread_read`"
        );
        assert!(render_md(&json!({"type": "reasoning", "text": "x"}), false).is_none());
        assert_eq!(
            render_md(&json!({"type": "user_input_request", "status": "pending", "title": "Pick"}), false).unwrap(),
            "> [!IMPORTANT]\n> **◆ the agent is asking you (`:T3Answer`)**\n> Pick\n"
        );
    }
}

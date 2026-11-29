//! Items as ANSI text, for the plain terminal view (`t3z watch`).
// TODO(07): goes away with the plain watch view.
use crate::{first_line, is_ask, re, tool_name_re};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;
use t3z_model::text::{c, clen, one_line, BOLD, DIM};
use t3z_model::Get;

fn style_md(line: &str) -> String {
    static B: OnceLock<Regex> = OnceLock::new();
    static T: OnceLock<Regex> = OnceLock::new();
    if line.starts_with('#') {
        return c(BOLD, line.trim_start_matches(['#', ' ']));
    }
    let line = re(&B, r"\*\*(.+?)\*\*").replace_all(line, |m: &regex::Captures| c(BOLD, &m[1]));
    re(&T, r"`([^`]+)`").replace_all(&line, |m: &regex::Captures| c("38;5;180", &m[1])).into_owned()
}

fn wrap(text: &str, indent: &str, width: usize) -> String {
    let w = width.saturating_sub(clen(indent) + 1).max(1);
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

/// Width used when the given one is too small to hold anything (under 6 columns).
const FALLBACK_WIDTH: usize = 100;

/// A transcript item as ANSI text for a terminal `width` columns wide, or `None` for items the
/// view doesn't show. Widths under 6 fall back to 100 columns.
pub fn render_item(it: &Value, verbose: bool, width: usize) -> Option<String> {
    let width = if width < 6 { FALLBACK_WIDTH } else { width };
    let (typ, st, text) = (it.st("type"), it.st("status"), it.st("text"));
    let more = if it.b("textTruncated") { c(DIM, " …(cut, /open for the rest)") } else { String::new() };
    let title = it.s("title");
    let line = |s: &str| one_line(s, width.saturating_sub(6));
    Some(match typ {
        "user_message" => format!("\n{}\n{}{more}", c("38;5;75;1", "› you"), wrap(text, "  ", width)),
        "assistant_message" => format!("\n{}{more}", wrap(text, "  ", width)),
        "reasoning" => {
            if !verbose {
                return None;
            }
            c(DIM, &format!("  · {}", line(if text.is_empty() { title.unwrap_or("thinking") } else { text })))
        }
        "command_execution" => {
            let mark = if st == "failed" { c("38;5;160", "✗") } else { c(DIM, "$") };
            let cmd = if text.is_empty() { "" } else { first_line(text.strip_prefix("$ ").unwrap_or(text)) };
            format!("  {mark} {}", c(DIM, &line(cmd)))
        }
        "file_change" => {
            let s = if text.is_empty() { "" } else { title.unwrap_or_else(|| first_line(text)) };
            format!("  {}{}", c("38;5;179", "✎ "), c(DIM, &line(s)))
        }
        "web_search" => format!("  {}", c(DIM, &format!("⌕ {}", line(title.unwrap_or(text))))),
        "dynamic_tool" | "mcp_tool_call" => {
            let mut name = title.map(String::from);
            if name.is_none() && text.trim_start().starts_with('{') {
                name = serde_json::from_str::<Value>(text)
                    .ok()
                    .and_then(|v| v.s("toolName").map(String::from))
                    .or_else(|| tool_name_re().captures(text).map(|m| m[1].to_string()));
            }
            let n = name.unwrap_or_else(|| if text.is_empty() { typ.to_string() } else { text.to_string() });
            format!("  {}", c(DIM, &format!("⚙ {}", line(n.strip_prefix("mcp__t3-code__").unwrap_or(&n)))))
        }
        "subagent" => format!(
            "  {}{}",
            c("38;5;141", "⇢ "),
            c(DIM, &line(title.unwrap_or(if text.is_empty() { "subagent" } else { text })))
        ),
        "error" => format!("  {}", c("38;5;160", &format!("✗ {}", one_line(&format!("{}: {text}", title.unwrap_or("error")), 300)))),
        "system_notice" => format!("  {}", c("38;5;179", &format!("! {}", line(title.unwrap_or(text))))),
        t if is_ask(t) => {
            let open = st == "running" || st == "pending";
            let head = format!("◆ the agent is asking you{}", if open { " — /answer to reply" } else { " (answered)" });
            format!("\n{}\n{}", c("38;5;208;1", &head), wrap(title.unwrap_or(text), "  ", width))
        }
        "compaction" => c(DIM, "  ⋯ context compacted"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plain_items() {
        assert_eq!(render_item(&json!({"type": "compaction"}), false, 80).unwrap(), c(DIM, "  ⋯ context compacted"));
        assert_eq!(
            render_item(&json!({"type": "mcp_tool_call", "text": "{\"toolName\": \"mcp__t3-code__x\"}"}), false, 80).unwrap(),
            format!("  {}", c(DIM, "⚙ x"))
        );
        let long = render_item(&json!({"type": "assistant_message", "text": "word ".repeat(40)}), false, 40).unwrap();
        assert!(long.lines().count() > 3);
        assert!(render_item(&json!({"type": "reasoning"}), false, 80).is_none());
        assert_eq!(render_item(&json!({"type": "reasoning"}), true, 80).unwrap(), c(DIM, "  · thinking"));
        // a too-narrow width falls back instead of cutting everything to "…"
        let tiny = render_item(&json!({"type": "web_search", "text": "chrono docs"}), false, 3).unwrap();
        assert_eq!(tiny, render_item(&json!({"type": "web_search", "text": "chrono docs"}), false, 100).unwrap());
    }
}

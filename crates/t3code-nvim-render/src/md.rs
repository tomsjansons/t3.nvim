//! Items as markdown, for the Neovim view.
use crate::{is_ask, tool_name_re};
use serde_json::Value;
use t3code_nvim_model::text::{squash, take};
use t3code_nvim_model::Get;

fn first(s: &str) -> String {
    take(&squash(s.split('\n').next().unwrap_or("")), 200)
}

/// A transcript item as markdown, or `None` for items the view doesn't show (reasoning unless
/// `verbose`, unknown types).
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
                        if f.is_empty() {
                            typ.to_string()
                        } else {
                            f
                        }
                    }
                },
            };
            format!("- ⚙ `{}`", name.strip_prefix("mcp__t3-code__").unwrap_or(&name))
        }
        "subagent" => format!("- ⇢ {}", first(title.unwrap_or(if text.is_empty() { "subagent" } else { text }))),
        "error" => format!("> [!CAUTION]\n> **{}**: {}\n", title.unwrap_or("error"), first(text)),
        "system_notice" => format!("> [!NOTE]\n> {}\n", first(title.unwrap_or(text))),
        t if is_ask(t) => {
            let open = !crate::is_final(it);
            let what = if t == "secret_request" { "the agent asks you for a secret" } else { "the agent is asking you" };
            let head = format!("{what}{}", if open { " (`:T3Answer`)" } else { " (answered)" });
            format!("> [!IMPORTANT]\n> **◆ {head}**\n> {}\n", first(title.unwrap_or(text)))
        }
        "compaction" => "*⋯ context compacted*".to_string(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    #[test]
    fn md_items() {
        assert_eq!(render_md(&json!({"type": "user_message", "text": "hi\n"}), false).unwrap(), "## › you\n\nhi\n");
        assert_eq!(render_md(&json!({"type": "command_execution", "text": "$ ls `x`\nmore"}), false).unwrap(), "- $ `ls 'x'`");
        assert_eq!(
            render_md(&json!({"type": "mcp_tool_call", "text": "{\"toolName\": \"mcp__t3-code__t3_thread_read\"}"}), false).unwrap(),
            "- ⚙ `t3_thread_read`"
        );
        assert!(render_md(&json!({"type": "reasoning", "text": "x"}), false).is_none());
        assert_eq!(
            render_md(&json!({"type": "user_input_request", "status": "pending", "title": "Pick"}), false).unwrap(),
            "> [!IMPORTANT]\n> **◆ the agent is asking you (`:T3Answer`)**\n> Pick\n"
        );
        // newer servers report an open question's item as "waiting"
        assert!(render_md(&json!({"type": "user_input_request", "status": "waiting", "title": "Pick"}), false).unwrap().contains(":T3Answer"));
        let secret = render_md(&json!({"type": "secret_request", "status": "waiting", "title": "Deploy key"}), false).unwrap();
        assert!(secret.contains("asks you for a secret (`:T3Answer`)") && secret.contains("Deploy key"), "{secret}");
    }

    /// Representative items, one snapshot each.
    fn fixtures() -> Vec<(&'static str, Value, bool)> {
        vec![
            ("user_message", json!({"type": "user_message", "text": "Fix the build\n\nIt fails on CI.\n"}), false),
            ("user_message_cut", json!({"type": "user_message", "text": "long…", "textTruncated": true}), false),
            ("assistant_message", json!({"type": "assistant_message", "text": "Done. **Tests** pass:\n\n```sh\ncargo test\n```\n"}), false),
            ("command_ok", json!({"type": "command_execution", "status": "completed", "text": "$ cargo build --release\n   Compiling t3code-nvim"}), false),
            ("command_failed", json!({"type": "command_execution", "status": "failed", "text": "$ false"}), false),
            ("file_change", json!({"type": "file_change", "title": "crates/t3code-nvim/src/main.rs", "text": "@@ -1 +1 @@"}), false),
            ("web_search", json!({"type": "web_search", "text": "chrono FixedOffset docs"}), false),
            ("mcp_tool_titled", json!({"type": "mcp_tool_call", "title": "mcp__t3-code__t3_thread_list"}), false),
            ("dynamic_tool_json", json!({"type": "dynamic_tool", "text": "{\"toolName\": \"Monitor\", \"input\": {}}"}), false),
            ("dynamic_tool_bare", json!({"type": "dynamic_tool"}), false),
            ("subagent", json!({"type": "subagent", "title": "Explore the repo"}), false),
            ("ask_open", json!({"type": "user_input_request", "status": "running", "title": "Which branch?\nmore"}), false),
            ("ask_answered", json!({"type": "link_request", "status": "completed", "text": "Sign in"}), false),
            ("error", json!({"type": "error", "title": "Usage limit", "text": "You hit the limit.\nRetry later."}), false),
            ("error_untitled", json!({"type": "error", "text": "boom"}), false),
            ("system_notice", json!({"type": "system_notice", "text": "Model switched"}), false),
            ("compaction", json!({"type": "compaction"}), false),
            ("reasoning_verbose", json!({"type": "reasoning", "text": "Let me think\nabout it"}), true),
            ("reasoning_title_verbose", json!({"type": "reasoning", "title": "Planning"}), true),
        ]
    }

    #[test]
    fn snapshots() {
        for (name, it, verbose) in fixtures() {
            insta::assert_snapshot!(name, render_md(&it, verbose).unwrap());
        }
    }

    #[test]
    fn hidden_items() {
        assert_eq!(render_md(&json!({"type": "reasoning", "text": "Let me think"}), false), None);
        assert_eq!(render_md(&json!({"type": "notification", "text": "x"}), true), None);
        assert_eq!(render_md(&json!(null), true), None);
    }

    proptest! {
        #[test]
        fn never_panics(typ in "[a-z_]{0,20}", text in ".{0,300}", title in proptest::option::of(".{0,40}"), st in "[a-z_]{0,12}", cut in any::<bool>()) {
            let it = json!({"type": typ, "text": text, "title": title, "status": st, "textTruncated": cut});
            let _ = render_md(&it, true);
            let _ = render_md(&it, false);
        }
    }
}

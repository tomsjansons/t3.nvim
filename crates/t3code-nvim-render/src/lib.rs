//! t3code-nvim's pure transcript rendering: one T3 transcript item as markdown (the Neovim view), plus
//! the image-line rewriting the Neovim view does.
//!
//! Nothing here touches the filesystem or the terminal: the terminal width and the image
//! lookups are passed in.
mod images;
mod md;

pub use images::{attached_re, is_image_path, md_image_re, remote_cache_name, rewrite_images, text_key, ImageResolver, IMAGE_EXTS};
pub use md::render_md;

use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;
use t3code_nvim_model::Get;

/// Item types that ask the user something (questions, secrets, links).
pub fn is_ask(typ: &str) -> bool {
    matches!(typ, "user_input_request" | "secret_request" | "link_request")
}

/// The item won't change any more (its status isn't one of the in-progress ones).
pub fn is_final(it: &Value) -> bool {
    !matches!(it.st("status"), "running" | "pending" | "waiting" | "in_progress" | "streaming")
}

pub(crate) fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

pub(crate) fn tool_name_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r#""toolName":\s*"([^"]+)""#)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finality() {
        assert!(is_final(&json!({})));
        assert!(is_final(&json!({"status": "completed"})));
        assert!(!is_final(&json!({"status": "streaming"})));
        assert!(!is_final(&json!({"status": "waiting"}))); // an open question (T3 0.1.13+)
        assert!(is_ask("secret_request") && !is_ask("user_message"));
    }
}

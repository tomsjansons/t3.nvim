//! t3code-nvim's pure transcript item helpers: which items ask the user something, which are
//! final, and the images an item's text names (with the image map's keys). Drawing items is
//! the client's job (`nvim/lua/t3/render.lua`).
//!
//! Nothing here touches the filesystem or the terminal.
mod images;

pub use images::{attached_re, image_paths, is_image_path, md_image_re, remote_cache_name, text_key, IMAGE_EXTS};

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

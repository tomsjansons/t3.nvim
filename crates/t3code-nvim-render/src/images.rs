//! Images in the transcript: attachment notes and markdown images in user and assistant
//! messages, which the Neovim view draws from local files.
use crate::re;
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;
use t3code_nvim_model::Get;

/// Extensions the view can draw (lowercase, with the dot).
pub const IMAGE_EXTS: &[&str] = &[".png", ".jpg", ".jpeg", ".gif", ".webp"];

/// The path names an image the view can draw.
pub fn is_image_path(path: &str) -> bool {
    let p = path.to_lowercase();
    IMAGE_EXTS.iter().any(|e| p.ends_with(e))
}

/// `[Attached image "name" is saved at: /path]`, the note T3 adds for an attachment.
pub fn attached_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r#"^\[Attached (?:image|file) "(.*?)" is saved at: (\S+)\]\s*$"#)
}

/// A line that is only a markdown image with an absolute path.
pub fn md_image_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^\s*!\[(.*?)\]\((/[^)\s]+)\)\s*$")
}

/// The image map's `by_text` key for a message t3code-nvim sent: `sha1(tid + "\n" + text.trim())`, hex.
/// (`~/.cache/t3code-nvim/images.json`, shared with every earlier t3code-nvim, Python included.)
pub fn text_key(tid: &str, text: &str) -> String {
    sha1_smol::Sha1::from(format!("{tid}\n{}", text.trim())).digest().to_string()
}

/// The file name a fetched copy of `remote` on environment `env_id` gets in the remote image
/// cache (`~/.cache/t3code-nvim/remote`): 16 hex digits of `sha1("<env>:<remote>")` plus the path's
/// extension, lowercased.
pub fn remote_cache_name(env_id: &str, remote: &str) -> String {
    let digest = sha1_smol::Sha1::from(format!("{env_id}:{remote}")).digest().to_string();
    let ext = std::path::Path::new(remote)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    format!("{}{ext}", &digest[..16])
}

/// The image paths the text of item `it` names, in order, each once: attachment notes in user
/// messages, and lines that are only a markdown image with an absolute path in user and
/// assistant messages. The client draws those lines with the local files the daemon resolves
/// for these paths.
pub fn image_paths(it: &Value) -> Vec<String> {
    let typ = it.st("type");
    if typ != "user_message" && typ != "assistant_message" {
        return vec![];
    }
    let mut out: Vec<String> = vec![];
    for line in it.st("text").split('\n') {
        let path = match attached_re().captures(line.trim()) {
            Some(h) if typ == "user_message" => h[2].to_string(),
            Some(_) => continue,
            None => match md_image_re().captures(line) {
                Some(h) => h[2].to_string(),
                None => continue,
            },
        };
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn patterns() {
        assert!(attached_re().is_match("[Attached image \"x.png\" is saved at: /tmp/t3code-nvim/abc.png]"));
        assert!(md_image_re().is_match("![x](/tmp/a.png)"));
        assert!(!md_image_re().is_match("![x](rel/a.png)"));
        assert!(is_image_path("/a/B.JPEG") && !is_image_path("/a/b.pdf"));
    }

    #[test]
    fn user_paths() {
        let it = json!({"type": "user_message", "text": "look\n[Attached image \"shot.png\" is saved at: /tmp/t3code-nvim/a.png]\n![](/r/b.png)\n![x](/missing.png)\n![again](/r/b.png)"});
        assert_eq!(image_paths(&it), ["/tmp/t3code-nvim/a.png", "/r/b.png", "/missing.png"]);
    }

    #[test]
    fn assistant_skips_attachment_notes() {
        let it = json!({"type": "assistant_message", "text": "[Attached image \"x.png\" is saved at: /tmp/x.png]\n![p](/tmp/p.png)"});
        assert_eq!(image_paths(&it), ["/tmp/p.png"]);
    }

    #[test]
    fn other_items_name_none() {
        assert!(image_paths(&json!({"type": "command_execution", "text": "![x](/a.png)"})).is_empty());
        assert!(image_paths(&json!(null)).is_empty());
    }
}

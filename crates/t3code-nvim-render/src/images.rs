//! Image lines in the Neovim view: attachment notes and markdown images in user and assistant
//! messages become `![name](local path)` lines the view can draw.
use crate::re;
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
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

/// Where the images in a transcript are on this machine. The binary implements it with the
/// image map file, `is_file` checks and background SSH fetches; tests use a fake.
pub trait ImageResolver {
    /// The local file to show for an image `path` as the transcript names it, or `None` to
    /// leave the line as it is.
    fn resolve(&mut self, path: &str) -> Option<String>;
    /// Local images t3code-nvim sent along with the user message `text` (they're shown after it).
    fn sent_with(&mut self, text: &str) -> Vec<String>;
}

/// Rewrite the image lines of `md`, the rendered markdown of item `it`. Only user and assistant
/// messages are touched, and attachment notes only in user messages. Each resolved image
/// becomes `![name](local)` plus a blank line; images sent with a user message that the text
/// didn't already show are appended.
pub fn rewrite_images(md: String, it: &Value, r: &mut impl ImageResolver) -> String {
    let typ = it.st("type");
    if typ != "user_message" && typ != "assistant_message" {
        return md;
    }
    let mut lines: Vec<String> = vec![];
    let mut shown: HashSet<String> = HashSet::new();
    for line in md.split('\n') {
        let (name, path) = if let Some(h) = attached_re().captures(line.trim()) {
            if typ != "user_message" {
                lines.push(line.to_string());
                continue;
            }
            (h[1].to_string(), h[2].to_string())
        } else if let Some(h) = md_image_re().captures(line) {
            (h[1].to_string(), h[2].to_string())
        } else {
            lines.push(line.to_string());
            continue;
        };
        let name = if name.is_empty() {
            std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        } else {
            name
        };
        match r.resolve(&path) {
            Some(l) => {
                lines.push(format!("![{name}]({l})"));
                lines.push(String::new());
                shown.insert(l);
            }
            None => lines.push(line.to_string()),
        }
    }
    if typ == "user_message" {
        for l in r.sent_with(it.st("text")) {
            if !shown.contains(&l) {
                lines.push(format!("![image]({l})"));
                lines.push(String::new());
            }
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_md;
    use serde_json::json;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Fake {
        map: HashMap<String, String>,
        sent: Vec<String>,
        asked: Vec<String>,
    }

    impl ImageResolver for Fake {
        fn resolve(&mut self, path: &str) -> Option<String> {
            self.asked.push(path.to_string());
            self.map.get(path).cloned()
        }
        fn sent_with(&mut self, _text: &str) -> Vec<String> {
            self.sent.clone()
        }
    }

    #[test]
    fn patterns() {
        assert!(attached_re().is_match("[Attached image \"x.png\" is saved at: /tmp/t3code-nvim/abc.png]"));
        assert!(md_image_re().is_match("![x](/tmp/a.png)"));
        assert!(!md_image_re().is_match("![x](rel/a.png)"));
        assert!(is_image_path("/a/B.JPEG") && !is_image_path("/a/b.pdf"));
    }

    #[test]
    fn rewrites_user_attachments() {
        let it = json!({"type": "user_message", "text": "look\n[Attached image \"shot.png\" is saved at: /tmp/t3code-nvim/a.png]\n![](/r/b.png)\n![x](/missing.png)"});
        let mut f = Fake::default();
        f.map.insert("/tmp/t3code-nvim/a.png".into(), "/cache/a.png".into());
        f.map.insert("/r/b.png".into(), "/cache/b.png".into());
        f.sent = vec!["/cache/a.png".into(), "/cache/c.png".into()];
        let out = rewrite_images(render_md(&it, false).unwrap(), &it, &mut f);
        assert_eq!(
            out,
            "## › you\n\nlook\n![shot.png](/cache/a.png)\n\n![b.png](/cache/b.png)\n\n![x](/missing.png)\n\n![image](/cache/c.png)\n"
        );
    }

    #[test]
    fn assistant_keeps_attachment_notes() {
        let it = json!({"type": "assistant_message", "text": "[Attached image \"x.png\" is saved at: /tmp/x.png]\n![p](/tmp/p.png)"});
        let mut f = Fake::default();
        f.map.insert("/tmp/x.png".into(), "/l/x.png".into());
        f.map.insert("/tmp/p.png".into(), "/l/p.png".into());
        f.sent = vec!["/l/never.png".into()];
        let out = rewrite_images(render_md(&it, false).unwrap(), &it, &mut f);
        assert_eq!(out, "[Attached image \"x.png\" is saved at: /tmp/x.png]\n![p](/l/p.png)\n\n");
        assert_eq!(f.asked, ["/tmp/p.png"]);
    }

    #[test]
    fn other_items_untouched() {
        let it = json!({"type": "command_execution", "text": "![x](/a.png)"});
        let mut f = Fake::default();
        assert_eq!(rewrite_images("same".into(), &it, &mut f), "same");
        assert!(f.asked.is_empty());
    }
}

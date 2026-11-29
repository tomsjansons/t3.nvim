//! `render_md` / `render_item` / image rewriting on arbitrary item JSON.
#![no_main]
use libfuzzer_sys::fuzz_target;
use serde_json::{json, Value};

struct Echo;
impl t3z_render::ImageResolver for Echo {
    fn resolve(&mut self, path: &str) -> Option<String> {
        (path.len() % 2 == 0).then(|| format!("/cache{path}"))
    }
    fn sent_with(&mut self, text: &str) -> Vec<String> {
        vec![format!("/sent/{}", text.len())]
    }
}

fn check(it: &Value) {
    for verbose in [false, true] {
        if let Some(md) = t3z_render::render_md(it, verbose) {
            let _ = t3z_render::rewrite_images(md, it, &mut Echo);
        }
        let _ = t3z_render::render_item(it, verbose, 1);
        let _ = t3z_render::render_item(it, verbose, 120);
    }
    let _ = t3z_render::is_final(it);
}

fuzz_target!(|data: &[u8]| {
    if let Ok(v) = serde_json::from_slice::<Value>(data) {
        check(&v);
    }
    // the same bytes as the fields of a well-typed item
    let s = String::from_utf8_lossy(data);
    let mut parts = s.splitn(4, '\u{1}');
    let (typ, status, title, text) = (parts.next(), parts.next(), parts.next(), parts.next());
    check(&json!({"type": typ, "status": status, "title": title, "text": text, "textTruncated": data.len() % 2 == 0}));
});

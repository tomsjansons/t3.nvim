//! `image_paths` and the item checks on arbitrary item JSON.
#![no_main]
use libfuzzer_sys::fuzz_target;
use serde_json::{json, Value};

fn check(it: &Value) {
    let paths = t3code_nvim_render::image_paths(it);
    let text = it.get("text").and_then(|t| t.as_str()).unwrap_or("");
    assert!(paths.iter().all(|p| text.contains(p.as_str())), "a path the text names");
    let _ = t3code_nvim_render::is_final(it);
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

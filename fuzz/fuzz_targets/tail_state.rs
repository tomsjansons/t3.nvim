//! `tail_state` on arbitrary text: as a JSON item list when it parses, else as item texts.
#![no_main]
use libfuzzer_sys::fuzz_target;
use serde_json::{json, Value};

fuzz_target!(|data: &[u8]| {
    if let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(data) {
        let _ = t3code_nvim_model::tail_state(&items, None);
        let _ = t3code_nvim_model::tail_state(&items, Some("r1"));
    }
    let text = String::from_utf8_lossy(data);
    let items: Vec<Value> = text
        .split('\u{0}')
        .enumerate()
        .map(|(i, t)| {
            let typ = ["mcp_tool_call", "dynamic_tool", "notification", "error"][i % 4];
            json!({"type": typ, "text": t, "title": if i % 3 == 0 { "t3_background_wait" } else { "" }, "runId": "r1"})
        })
        .collect();
    let st = t3code_nvim_model::tail_state(&items, Some("r1"));
    assert!(st.map(|t| t.as_str()).is_none_or(|s| s == "waiting" || s == "limited"));
});

//! Pending requests (questions, approvals), however the server spells them.
use crate::json::{Get, Obj};
use serde_json::Value;

/// Pending request ids from a `t3_pending_request` list result.
pub fn request_ids(lst: &Obj) -> Vec<String> {
    let v = ["requests", "requestIds", "pending"]
        .iter()
        .map(|k| lst.arr(k))
        .find(|a| !a.is_empty())
        .unwrap_or_default();
    v.iter()
        .filter_map(|r| match r {
            Value::String(s) => Some(s.clone()),
            _ => r.s("requestId").or(r.s("id")).map(String::from),
        })
        .collect()
}

/// The questions of one request, at the top level or under `request`.
pub fn request_questions(req: &Obj) -> Vec<Value> {
    let q = req.arr("questions");
    if !q.is_empty() {
        return q;
    }
    req.get("request").map(|r| r.arr("questions")).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::obj;
    use serde_json::json;

    #[test]
    fn spellings() {
        assert_eq!(request_ids(&obj(json!({"requests": ["a", {"requestId": "b"}, {"id": "c"}, 3]}))), ["a", "b", "c"]);
        assert_eq!(request_ids(&obj(json!({"requests": [], "pending": [{"id": "x"}]}))), ["x"]);
        assert!(request_ids(&obj(json!({}))).is_empty());
        assert_eq!(request_questions(&obj(json!({"request": {"questions": [1]}}))), [json!(1)]);
        assert_eq!(request_questions(&obj(json!({"questions": [2], "request": {"questions": [1]}}))), [json!(2)]);
    }
}

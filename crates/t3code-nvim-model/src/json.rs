//! Loose access to T3's JSON: missing, null and wrong-typed fields read as empty, like the
//! Python t3code-nvim did.
use serde_json::{Map, Value};

/// A JSON object: a thread row, a project, a tool result.
pub type Obj = Map<String, Value>;

/// Forgiving field access on JSON objects.
pub trait Get {
    /// A non-empty string field.
    fn s(&self, k: &str) -> Option<&str>;
    /// A string field, `""` when missing or empty.
    fn st(&self, k: &str) -> &str {
        self.s(k).unwrap_or("")
    }
    /// An integer field (floats are truncated), 0 when missing.
    fn i(&self, k: &str) -> i64;
    /// A field's Python truthiness.
    fn b(&self, k: &str) -> bool;
    /// An array field, empty when missing.
    fn arr(&self, k: &str) -> Vec<Value>;
}

fn int(v: Option<&Value>) -> i64 {
    v.and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))).unwrap_or(0)
}

impl Get for Obj {
    fn s(&self, k: &str) -> Option<&str> {
        self.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
    }
    fn i(&self, k: &str) -> i64 {
        int(self.get(k))
    }
    fn b(&self, k: &str) -> bool {
        truthy(self.get(k))
    }
    fn arr(&self, k: &str) -> Vec<Value> {
        self.get(k).and_then(|v| v.as_array()).cloned().unwrap_or_default()
    }
}

impl Get for Value {
    fn s(&self, k: &str) -> Option<&str> {
        self.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
    }
    fn i(&self, k: &str) -> i64 {
        int(self.get(k))
    }
    fn b(&self, k: &str) -> bool {
        truthy(self.get(k))
    }
    fn arr(&self, k: &str) -> Vec<Value> {
        self.get(k).and_then(|v| v.as_array()).cloned().unwrap_or_default()
    }
}

/// Python truthiness of a JSON value.
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// A value as an object; anything else becomes an empty one.
pub fn obj(v: Value) -> Obj {
    match v {
        Value::Object(m) => m,
        _ => Obj::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn loose_access() {
        let v = json!({"a": "", "b": "x", "n": 2.7, "z": 0, "l": [1], "o": {}});
        assert_eq!(v.s("a"), None);
        assert_eq!(v.st("b"), "x");
        assert_eq!(v.i("n"), 2);
        assert!(!v.b("z") && v.b("l") && !v.b("o") && !v.b("missing"));
        assert_eq!(obj(json!([1])), Obj::new());
    }
}

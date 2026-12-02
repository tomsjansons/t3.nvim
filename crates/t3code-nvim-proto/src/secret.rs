//! Secret requests: an agent's `request_secret` card, which T3 shows instead of asking in
//! chat. The value the user types goes to T3's secret store; the agent only ever gets a
//! one-use reference (or a file path), never the value.
//!
//! T3 answers these over its WebSocket RPC (`secrets.answerRequest`), which refuses MCP
//! tokens, so the daemon answers them with its own standard session (`login{secrets}`).
//!
//! A value travels as a [`Secret`]: it never prints (`Debug` shows `<secret>`) and its bytes
//! are overwritten when it is dropped. Copies the JSON layers make on the way (the frame's
//! line, its parsed `Value`) are not; this is about logs, not memory forensics.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use t3code_nvim_model::ThreadKey;

/// A value only the user and T3's secret store should see. Never printed; zeroed on drop.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    /// Wrap a value.
    pub fn new(value: impl Into<String>) -> Secret {
        Secret(value.into())
    }

    /// The value, to hand to T3 and nothing else.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Empty once surrounding whitespace is gone (T3 refuses those).
    pub fn is_blank(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<secret>")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        // SAFETY: zero bytes are valid UTF-8, so the string stays a valid `String`.
        let bytes = unsafe { self.0.as_mut_vec() };
        for b in bytes.iter_mut() {
            // volatile: the compiler must not skip a write to memory about to be freed
            unsafe { std::ptr::write_volatile(b, 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

/// One open secret card, as `questions` lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SecretAsk {
    /// The card's transcript item (T3's `turnItemId`).
    pub item_id: String,
    /// The thread the card belongs to: the key's own, or a subagent's whose items the
    /// transcript shows.
    pub thread_id: String,
    /// What the card asks for, as the transcript names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// `secret.card`: read one card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SecretCardParams {
    /// The chat it shows in.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// [`SecretAsk::item_id`].
    pub item_id: String,
    /// [`SecretAsk::thread_id`].
    pub thread_id: String,
}

/// What to answer a card with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SecretAnswer {
    /// Save the value(s): `secret` for a card without fields, `values` (every field, by
    /// name) for one with them.
    Save {
        /// The one value.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secret: Option<Secret>,
        /// Field name → value.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        values: Option<BTreeMap<String, Secret>>,
    },
    /// Refuse: the agent is told to go on without it.
    Decline,
}

impl SecretAnswer {
    /// Why T3 would refuse this answer's shape, before asking it: a save names exactly one of
    /// `secret` / `values`, and no value is blank.
    pub fn problem(&self) -> Option<&'static str> {
        match self {
            SecretAnswer::Decline => None,
            SecretAnswer::Save { secret: Some(s), values: None } => s.is_blank().then_some("the value is empty"),
            SecretAnswer::Save { secret: None, values: Some(v) } if v.is_empty() => Some("no values"),
            SecretAnswer::Save { secret: None, values: Some(v) } => {
                v.values().any(Secret::is_blank).then_some("a value is empty")
            }
            SecretAnswer::Save { .. } => Some("a save carries either `secret` or `values`"),
        }
    }
}

/// `secret.answer`: answer one card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SecretAnswerParams {
    /// The chat it shows in.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// [`SecretAsk::item_id`].
    pub item_id: String,
    /// [`SecretAsk::thread_id`].
    pub thread_id: String,
    /// The answer.
    pub answer: SecretAnswer,
}

/// One value a card with several asks for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SecretField {
    /// The key in [`SecretAnswer::Save`]'s `values`.
    pub name: String,
    /// What to show.
    pub label: String,
    /// A hint for the input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    /// Hide what is typed (false for things like an email address).
    pub secret: bool,
}

/// `secret.card`'s result: the card as T3 shows it. It never holds a value: T3 doesn't give
/// them back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SecretCard {
    /// The card's item.
    pub item_id: String,
    /// Its thread.
    pub thread_id: String,
    /// Its title ("GitHub webhook secret").
    pub label: String,
    /// What it is for and where to get it.
    pub reason: String,
    /// A sign-in or setup page for the value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// A hint for a card without fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    /// The agent gets the value as a file to use in commands (`"file"`), not a reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
    /// Several values in one card; empty: one value (`secret`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<SecretField>,
    /// `pending` (open), `saved`, `declined` or `cancelled`.
    pub status: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_never_prints_and_round_trips() {
        let s = Secret::new("hunter2");
        assert_eq!(format!("{s:?}"), "<secret>");
        let a = SecretAnswer::Save { secret: Some(s.clone()), values: None };
        assert!(!format!("{a:?}").contains("hunter2"));
        let v = serde_json::to_value(&a).unwrap();
        assert_eq!(v, serde_json::json!({"type": "save", "secret": "hunter2"}));
        assert_eq!(serde_json::from_value::<SecretAnswer>(v).unwrap(), a);
    }

    #[test]
    fn answer_shapes() {
        let save = |secret: Option<&str>, values: Option<&[(&str, &str)]>| SecretAnswer::Save {
            secret: secret.map(Secret::new),
            values: values.map(|v| v.iter().map(|(k, x)| (k.to_string(), Secret::new(*x))).collect()),
        };
        assert_eq!(SecretAnswer::Decline.problem(), None);
        assert_eq!(save(Some("x"), None).problem(), None);
        assert!(save(Some("  "), None).problem().is_some());
        assert_eq!(save(None, Some(&[("a", "1"), ("b", "2")])).problem(), None);
        assert!(save(None, Some(&[("a", "1"), ("b", " ")])).problem().is_some());
        assert!(save(None, Some(&[])).problem().is_some());
        assert!(save(None, None).problem().is_some());
        assert!(save(Some("x"), Some(&[("a", "1")])).problem().is_some());
        assert_eq!(
            serde_json::from_value::<SecretAnswer>(serde_json::json!({"type": "decline"})).unwrap(),
            SecretAnswer::Decline
        );
    }
}

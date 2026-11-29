//! Daemon → client notifications: [`Event`].
//!
//! Events about one thread carry its `key` and a `seq`: a per-key counter that only goes up, so a
//! client that reconnects can `thread.open{since: seq}` and get just what it missed.
use crate::error::{ErrorKind, ProtoError};
use crate::frame::Frame;
use crate::request::split;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use t3z_model::{State, ThreadKey};

/// A thread row as t3z-model normalizes it (`env`, `threadId`, `state`, `title`, …).
pub type Row = Map<String, Value>;

/// `threads`: the list, once in full, then as changes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Threads {
    /// Every row (first event after `list.sub`, and after a `reset`).
    Full {
        /// The rows.
        full: Vec<Row>,
    },
    /// Rows that changed or appeared, and keys that went away.
    Delta {
        /// New or changed rows.
        #[serde(default)]
        upsert: Vec<Row>,
        /// Gone.
        #[serde(default)]
        #[schemars(with = "Vec<String>")]
        remove: Vec<ThreadKey>,
    },
}

/// One environment's status in `envs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EnvStatus {
    /// T3's environment id.
    pub id: String,
    /// Its label.
    pub label: String,
    /// This machine.
    pub local: bool,
    /// Why it can't be read right now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Threads that can't be read through the link (an older T3 there).
    #[serde(default)]
    pub skipped: u64,
    /// It runs an older T3 that t3z reads project by project.
    #[serde(default)]
    pub legacy: bool,
}

/// `envs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Envs {
    /// Every environment.
    pub envs: Vec<EnvStatus>,
}

/// An event with only its key and seq (`reset`, `settled`, `focus`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KeySeq {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// Its per-key sequence number.
    pub seq: u64,
}

/// `append`: chat lines (markdown).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Append {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// Sequence number.
    pub seq: u64,
    /// The lines.
    pub lines: Vec<String>,
}

/// `meta`: the chat's header.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Meta {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// Sequence number.
    pub seq: u64,
    /// The thread's title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The machine's label.
    pub machine: String,
    /// This machine.
    pub local: bool,
    /// The model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The worktree path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// T3's link to the thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// Schema stand-in for [`State`]'s wire names.
#[derive(JsonSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
enum StateName {
    NeedsYou,
    Limited,
    Failed,
    Done,
    Running,
    Waiting,
    Idle,
    Settled,
}

/// `state`: the thread's state changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StateEvent {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// Sequence number.
    pub seq: u64,
    /// The new state.
    #[schemars(with = "StateName")]
    pub state: State,
    /// Its glyph (`◆`, …).
    pub glyph: String,
    /// Its label (`NEEDS YOU`, …).
    pub label: String,
    /// A short detail line.
    #[serde(default)]
    pub detail: String,
    /// The title, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// `image`: a fetched image is now on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Image {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// Sequence number.
    pub seq: u64,
    /// The local file.
    pub path: String,
}

/// One pending request in `questions`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PendingRequest {
    /// Its id, for `answer`.
    pub request_id: String,
    /// Its questions as T3 sends them (`id`, `header`, `question`, `options`).
    pub questions: Vec<Value>,
}

/// `questions`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Questions {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// Sequence number.
    pub seq: u64,
    /// The open requests.
    pub requests: Vec<PendingRequest>,
}

/// `info` and `error`: a message for the user, about one thread or none. A keyed message
/// carries that key's `seq`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Message {
    /// The thread, if it's about one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub key: Option<ThreadKey>,
    /// Sequence number (with `key`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// The text.
    pub msg: String,
    /// For `error`: its kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<ErrorKind>,
}

/// `osc`: an escape sequence for the pane that shows this thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Osc {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// Sequence number.
    pub seq: u64,
    /// The sequence to write, as is.
    pub seq_str: String,
}

/// The daemon connection's state, as a client sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnState {
    /// Connected and greeted.
    Up,
    /// Lost; reconnecting.
    Reconnecting,
    /// Gave up.
    Down,
}

/// `conn`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Conn {
    /// The state.
    pub state: ConnState,
    /// Why, when not up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
}

/// Every event. Serialized adjacently tagged, like [`crate::Request`]: the JSON-RPC
/// notification shape minus `jsonrpc`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "method", content = "params")]
pub enum Event {
    /// The thread list.
    #[serde(rename = "threads")]
    Threads(Threads),
    /// Per-environment status.
    #[serde(rename = "envs")]
    Envs(Envs),
    /// Clear this chat; a replay follows.
    #[serde(rename = "reset")]
    Reset(KeySeq),
    /// Chat lines.
    #[serde(rename = "append")]
    Append(Append),
    /// Chat header.
    #[serde(rename = "meta")]
    Meta(Meta),
    /// State change.
    #[serde(rename = "state")]
    State(StateEvent),
    /// An image arrived.
    #[serde(rename = "image")]
    Image(Image),
    /// Pending questions.
    #[serde(rename = "questions")]
    Questions(Questions),
    /// A note.
    #[serde(rename = "info")]
    Info(Message),
    /// A failure.
    #[serde(rename = "error")]
    Error(Message),
    /// The thread was settled.
    #[serde(rename = "settled")]
    Settled(KeySeq),
    /// The user jumped to this thread from the inbox (to `main`).
    #[serde(rename = "focus")]
    Focus(KeySeq),
    /// An escape sequence (to the key's OSC recipient).
    #[serde(rename = "osc")]
    Osc(Osc),
    /// The connection's state.
    #[serde(rename = "conn")]
    Conn(Conn),
}

impl Event {
    /// Every event name, in declaration order.
    pub const METHODS: [&'static str; 14] = [
        "threads", "envs", "reset", "append", "meta", "state", "image", "questions", "info", "error", "settled",
        "focus", "osc", "conn",
    ];

    /// An `error` event from a typed error.
    pub fn error(key: Option<(ThreadKey, u64)>, e: &ProtoError) -> Event {
        let (key, seq) = key.map(|(k, s)| (Some(k), Some(s))).unwrap_or((None, None));
        Event::Error(Message { key, seq, msg: e.message.clone(), code: Some(e.kind) })
    }

    /// This event's name.
    pub fn method(&self) -> &'static str {
        let i = match self {
            Event::Threads(_) => 0,
            Event::Envs(_) => 1,
            Event::Reset(_) => 2,
            Event::Append(_) => 3,
            Event::Meta(_) => 4,
            Event::State(_) => 5,
            Event::Image(_) => 6,
            Event::Questions(_) => 7,
            Event::Info(_) => 8,
            Event::Error(_) => 9,
            Event::Settled(_) => 10,
            Event::Focus(_) => 11,
            Event::Osc(_) => 12,
            Event::Conn(_) => 13,
        };
        Event::METHODS[i]
    }

    /// The thread and seq, for per-thread events.
    pub fn key_seq(&self) -> Option<(&ThreadKey, u64)> {
        match self {
            Event::Reset(e) | Event::Settled(e) | Event::Focus(e) => Some((&e.key, e.seq)),
            Event::Append(e) => Some((&e.key, e.seq)),
            Event::Meta(e) => Some((&e.key, e.seq)),
            Event::State(e) => Some((&e.key, e.seq)),
            Event::Image(e) => Some((&e.key, e.seq)),
            Event::Questions(e) => Some((&e.key, e.seq)),
            Event::Osc(e) => Some((&e.key, e.seq)),
            Event::Info(m) | Event::Error(m) => m.key.as_ref().zip(m.seq),
            Event::Threads(_) | Event::Envs(_) | Event::Conn(_) => None,
        }
    }

    /// Parse a notification's method and params (unknown events are `bad_request`).
    pub fn parse(method: &str, params: Option<Value>) -> Result<Event, ProtoError> {
        if !Event::METHODS.contains(&method) {
            return Err(ProtoError::unknown_method(method));
        }
        let mut m = Map::new();
        m.insert("method".into(), method.into());
        m.insert("params".into(), params.unwrap_or_else(|| Value::Object(Map::new())));
        serde_json::from_value(Value::Object(m)).map_err(|e| ProtoError::invalid_params(method, e))
    }

    /// Parse a notification frame.
    pub fn from_frame(f: &Frame) -> Result<Event, ProtoError> {
        match f {
            Frame::Notification { method, params } => Event::parse(method, params.clone()),
            _ => Err(ProtoError::bad_request("expected a notification")),
        }
    }

    /// As a notification frame.
    pub fn to_frame(&self) -> Frame {
        let (method, params) = split(serde_json::to_value(self).expect("events serialize"));
        Frame::Notification { method, params }
    }
}

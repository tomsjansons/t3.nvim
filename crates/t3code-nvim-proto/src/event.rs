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
use t3code_nvim_model::{State, ThreadKey};

/// A thread row as t3code-nvim-model normalizes it (`env`, `threadId`, `state`, `title`, …).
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
    Delta(ThreadsDelta),
}

/// `threads` as changes. Unknown fields are refused, so a malformed `{full}` can't read as an
/// empty delta.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadsDelta {
    /// New or changed rows.
    #[serde(default)]
    pub upsert: Vec<Row>,
    /// Gone.
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub remove: Vec<ThreadKey>,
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
    /// It runs an older T3 that t3code-nvim reads project by project.
    #[serde(default)]
    pub legacy: bool,
    /// Its first listing hasn't come back yet.
    #[serde(default)]
    pub loading: bool,
}

/// `envs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Envs {
    /// Every environment.
    pub envs: Vec<EnvStatus>,
}

/// `reset`: clear and replay. With a key: that chat (its `seq` restarts the replay). Without
/// one: the whole connection (after an overflow or a daemon restart): every open chat is
/// replayed and the list resends `{full}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Reset {
    /// The chat, or none for everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub key: Option<ThreadKey>,
    /// The key's sequence number (with `key`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
}

/// An event with only its key and seq (`settled`, `focus`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KeySeq {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// Its per-key sequence number.
    pub seq: u64,
}

/// Where a transcript item stands, as the follower saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// An open question (or secret/link request), shown before it is final.
    Ask,
    /// A finished item.
    Final,
    /// A question shown earlier as `ask` was answered.
    AnsweredAsk,
}

/// An image a transcript item's text names, and the file on this machine to show for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ItemImage {
    /// The path as the text has it.
    pub path: String,
    /// The local file (a remote one may still be on its way: an `image` event follows).
    pub local: String,
}

/// One T3 transcript item, for the client to draw: T3's fields, plus the images the daemon
/// resolved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Item {
    /// T3's item id.
    #[serde(default)]
    pub id: String,
    /// T3's item type (`user_message`, `assistant_message`, `reasoning`, `command_execution`, …).
    #[serde(rename = "type")]
    pub typ: String,
    /// T3's status (`completed`, `failed`, `running`, …; may be empty).
    #[serde(default)]
    pub status: String,
    /// The text (at most 20000 chars).
    #[serde(default)]
    pub text: String,
    /// The title, when T3 has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// T3 cut the text short.
    #[serde(default)]
    pub truncated: bool,
    /// Where it stands.
    pub phase: Phase,
    /// The images the text names that can be shown, with their local files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ItemImage>,
    /// Local images t3code-nvim sent along with this user message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sent: Vec<String>,
}

/// `item`: a transcript item (new, or its final form).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ItemEvent {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// Sequence number.
    pub seq: u64,
    /// The item.
    pub item: Item,
}

/// `transition`: the thread moved to another state while followed (a divider in the chat).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Transition {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// Sequence number.
    pub seq: u64,
    /// The new state.
    #[schemars(with = "StateName")]
    pub state: State,
    /// Its label (`DONE`, …).
    pub label: String,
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
    /// The open secret cards (answer with `secret.card` / `secret.answer`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<crate::secret::SecretAsk>,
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
    /// For `error`: the T3 tool that failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

/// `osc`: an escape sequence for the thread's notifier pane to write to its terminal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Osc {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// Sequence number.
    pub seq: u64,
    /// The escape sequence to write to the terminal, as is.
    pub data: String,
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
    Reset(Reset),
    /// A transcript item.
    #[serde(rename = "item")]
    Item(ItemEvent),
    /// A state change divider in the chat.
    #[serde(rename = "transition")]
    Transition(Transition),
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
    pub const METHODS: [&'static str; 15] = [
        "threads",
        "envs",
        "reset",
        "item",
        "transition",
        "meta",
        "state",
        "image",
        "questions",
        "info",
        "error",
        "settled",
        "focus",
        "osc",
        "conn",
    ];

    /// An `error` event from a typed error.
    pub fn error(key: Option<(ThreadKey, u64)>, e: &ProtoError) -> Event {
        let (key, seq) = key.map(|(k, s)| (Some(k), Some(s))).unwrap_or((None, None));
        Event::Error(Message { key, seq, msg: e.message.clone(), code: Some(e.kind), tool: e.tool.clone() })
    }

    /// This event's name.
    pub fn method(&self) -> &'static str {
        let i = match self {
            Event::Threads(_) => 0,
            Event::Envs(_) => 1,
            Event::Reset(_) => 2,
            Event::Item(_) => 3,
            Event::Transition(_) => 4,
            Event::Meta(_) => 5,
            Event::State(_) => 6,
            Event::Image(_) => 7,
            Event::Questions(_) => 8,
            Event::Info(_) => 9,
            Event::Error(_) => 10,
            Event::Settled(_) => 11,
            Event::Focus(_) => 12,
            Event::Osc(_) => 13,
            Event::Conn(_) => 14,
        };
        Event::METHODS[i]
    }

    /// The thread and seq, for per-thread events.
    pub fn key_seq(&self) -> Option<(&ThreadKey, u64)> {
        match self {
            Event::Reset(e) => e.key.as_ref().zip(e.seq),
            Event::Settled(e) | Event::Focus(e) => Some((&e.key, e.seq)),
            Event::Item(e) => Some((&e.key, e.seq)),
            Event::Transition(e) => Some((&e.key, e.seq)),
            Event::Meta(e) => Some((&e.key, e.seq)),
            Event::State(e) => Some((&e.key, e.seq)),
            Event::Image(e) => Some((&e.key, e.seq)),
            Event::Questions(e) => Some((&e.key, e.seq)),
            Event::Osc(e) => Some((&e.key, e.seq)),
            Event::Info(m) | Event::Error(m) => m.key.as_ref().zip(m.seq),
            Event::Threads(_) | Event::Envs(_) | Event::Conn(_) => None,
        }
    }

    /// Parse a notification's method and params. `Ok(None)` for an event this version doesn't
    /// know: clients must ignore those (a newer daemon may send more). Known events with bad
    /// params are `bad_request`.
    pub fn parse(method: &str, params: Option<Value>) -> Result<Option<Event>, ProtoError> {
        if !Event::METHODS.contains(&method) {
            return Ok(None);
        }
        let mut m = Map::new();
        m.insert("method".into(), method.into());
        m.insert("params".into(), params.unwrap_or_else(|| Value::Object(Map::new())));
        serde_json::from_value(Value::Object(m)).map(Some).map_err(|e| ProtoError::invalid_params(method, e))
    }

    /// Parse a notification frame (`Ok(None)`: an unknown event, to ignore).
    pub fn from_frame(f: &Frame) -> Result<Option<Event>, ProtoError> {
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

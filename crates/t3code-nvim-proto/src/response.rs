//! Typed `result`s for the calls that return more than an acknowledgement.
//!
//! Calls not listed here answer with [`Ack`] (`{}`); their effects arrive as events.
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use t3code_nvim_model::ThreadKey;

use crate::event::{EnvStatus, Item};

/// An empty success.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Ack {}

/// `hello`'s result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Welcome {
    /// The daemon's t3code-nvim version.
    pub version: String,
    /// The daemon's protocol version.
    pub protocol: u32,
    /// The daemon's process id.
    pub pid: u32,
    /// The t3code-nvim executable the daemon runs (a client of an older build can re-run itself as it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
}

/// One choice in `snooze.presets`' result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnoozeChoice {
    /// What to pass as `snooze{preset_id}`; [`UNSNOOZE`] and [`CUSTOM`] are t3code-nvim's two extras
    /// (namespaced, so no T3 preset id can clash with them).
    pub id: String,
    /// What to show (`"1 hour"`, `"Tomorrow 09:00"`, …).
    pub label: String,
    /// When it wakes, resolved now; absent for the extras.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
}

/// The `snooze.presets` choice that unsnoozes.
pub const UNSNOOZE: &str = "t3code-nvim:unsnooze";
/// The `snooze.presets` choice that asks for a span (`snooze{span}`).
pub const CUSTOM: &str = "t3code-nvim:custom";

/// `snooze.presets`' result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnoozeChoices {
    /// In menu order.
    pub choices: Vec<SnoozeChoice>,
}

/// `projects`' result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Projects {
    /// T3's project objects (`id`, `title`, `workspaceRoot`, …), archived and deleted ones left out.
    pub projects: Vec<Map<String, Value>>,
}

/// `thread.more`'s result: older transcript items, to put above what the client shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct More {
    /// The items, oldest first (all `final`).
    pub items: Vec<Item>,
    /// The T3 position of the oldest item read: pass it as the next `thread.more{before}`
    /// (`0`: nothing older is left).
    pub first: u64,
}

/// `launch`'s result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Launched {
    /// The new thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
}

/// `term.open`'s result: the thread's terminal session (`t3@<machine>-<tag>`), running (the
/// daemon created it in the background if it wasn't). A client in Zellij switches to it with
/// `zellij action switch-session <session>`; elsewhere, `attach` is the command to run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TermOpened {
    /// The Zellij session.
    pub session: String,
    /// It was just created.
    #[serde(default)]
    pub created: bool,
    /// The shell command that attaches to it from outside Zellij (`zellij attach <session>`).
    pub attach: String,
}

/// One thing `complete` offers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompletionItem {
    /// What goes into the message: a path relative to `cwd` (directories end in `/`), or the
    /// command as typed (`/name`; a Codex skill is `$name`).
    pub word: String,
    /// `file`, `dir`, `skill` or `command`.
    pub kind: String,
    /// A one-line description (skills and commands).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info: Option<String>,
    /// Where it comes from (`project`, `user`, a plugin's name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// `complete`'s result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Completions {
    /// The directory the files are relative to (the thread's worktree, else its project root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The items.
    pub items: Vec<CompletionItem>,
    /// The listing was cut short.
    #[serde(default)]
    pub truncated: bool,
}

/// `status`' result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Status {
    /// The daemon's t3code-nvim version.
    pub version: String,
    /// The protocol version.
    pub protocol: u32,
    /// Its process id.
    pub pid: u32,
    /// Connected clients.
    pub clients: u32,
    /// Followed threads.
    pub followed: u32,
    /// Seconds since it started.
    pub uptime_secs: u64,
    /// Environments.
    pub envs: Vec<EnvStatus>,
    /// T3 accepts t3code-nvim's token (false after the environment list was refused for it; `login`).
    #[serde(default = "yes")]
    pub signed_in: bool,
    /// The t3code-nvim executable it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
}

fn yes() -> bool {
    true
}

//! t3code-nvim's daemon core, sans IO: `Hub::handle(Input) -> Vec<Effect>`.
//!
//! The hub holds every piece of daemon state (clients, the thread list, followers, the signal
//! engine, the lifecycle journal) and never performs IO. The daemon (chunk 04) feeds it
//! [`Input`]s (frames from clients, T3 results, inbox events, timer ticks), each stamped with
//! `now`, and carries out the [`Effect`]s it returns (T3 calls on a per-environment client
//! pool, ops such as uploads and image fetches, frames to clients, inbox signals, persistence,
//! the next timer).
//!
//! ```text
//!  clients ──frames──►┐                      ┌──► CallT3 / Ops ──► daemon pools ──► T3Result / OpsResult ─┐
//!  inbox ──events────►│ Hub::handle(Input) ──┤──► Send{client, frame} ──► sockets                         │
//!  timers ──Tick─────►┘        ▲             └──► InboxSignal/Track/Seen/Retire, Lifecycle, Persist, …   │
//!                              └──────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! Modules, one concern each:
//! - [`io`]: the input and effect types;
//! - `clients`: connections, the hello rules, the bounded outgoing queue;
//! - `list`: environment pollers (projects cache, legacy per-project reads, tails), the list
//!   subscription and its deltas, `envs` status;
//! - `follow`: shared followers per thread with a replayable backlog and per-key `seq`;
//! - `images`: the daemon's image map snapshot and remote image fetches;
//! - `signals`: one `t3code_nvim_signals::Tracker` fed by list rows and followers, the seen calculus,
//!   the single OSC recipient (the key's notifier pane), the inbox context;
//! - `life`: `t3code_nvim_lifecycle::diff` on list refreshes, the action journal, the policy;
//! - `requests`: every client request;
//! - `secrets`: `secret.card` / `secret.answer` (T3's WebSocket RPC, through ops);
//! - `term`: `term.open` (the thread's terminal session) and which threads have one;
//! - `timers`: ticks, idle shutdown, persistence.
//!
//! The hub depends only on pure crates. It emits `InboxSignal` effects and never sees the
//! daemon's `Inbox` trait.
use chrono::{DateTime, TimeZone, Utc};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;
use t3code_nvim_lifecycle::{DefaultClassifier, DefaultPolicy, LifecyclePolicy, SettleClassifier};
use t3code_nvim_model::snooze::Preset;
use t3code_nvim_model::{Env, ThreadKey};
use t3code_nvim_signals::{Attention, DoneMode};

mod calls;
mod clients;
mod complete;
mod cwds;
mod follow;
mod images;
pub mod io;
mod life;
mod list;
pub mod park;
mod questions;
mod requests;
mod secrets;
mod signals;
mod term;
mod timers;

pub use calls::{op_timeout, GRACE};
pub use io::{ClientId, Corr, Effect, ErrorInfo, InboxEvent, Input, InputKind, Lane, Op, Persist};
pub use signals::{PENDING_CAP, READOPT_GRACE};

/// Turns an attention into the escape sequences a key's notifier pane writes to its terminal.
/// The Zellij one lives with the Zellij inbox (`t3code_nvim_inbox_zellij::osc::encode`); without one,
/// no `osc` events are sent.
pub type OscEncoder = Box<dyn Fn(&Attention) -> Vec<String> + Send>;

/// Limits of a client's outgoing queue. Past the soft limits the client's streams are dropped
/// and it gets `reset`; past the hard limits (replies keep coming) it is disconnected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueLimits {
    /// Frames queued before streams are dropped.
    pub frames: u64,
    /// Bytes queued before streams are dropped.
    pub bytes: u64,
    /// Hard limits are these times the soft ones.
    pub hard_factor: u64,
}

impl Default for QueueLimits {
    fn default() -> Self {
        QueueLimits { frames: 4096, bytes: 8 << 20, hard_factor: 2 }
    }
}

/// How the hub behaves. Everything here has a default except the time zone.
pub struct HubConfig<Tz: TimeZone> {
    /// The daemon's t3code-nvim version (hellos must match it).
    pub version: String,
    /// The daemon's process id (for `hello` and `status`).
    pub pid: u32,
    /// The daemon's executable (for `hello` and `status`).
    pub exe: Option<String>,
    /// The user's time zone, for snooze presets (`chrono::Local` in the daemon).
    pub tz: Tz,
    /// How finished turns are reported (`T3CODE_NVIM_DONE`).
    pub done_mode: DoneMode,
    /// List poll interval for this machine.
    pub local_every: Duration,
    /// List poll interval for linked machines.
    pub remote_every: Duration,
    /// How long a machine's project list is reused.
    pub projects_ttl: Duration,
    /// Rows per list read.
    pub list_limit: i64,
    /// Items of history a new follower starts with when `thread.open` names none.
    pub history: i64,
    /// How long a follower outlives its last subscriber.
    pub follower_linger: Duration,
    /// Keep a follower on every active thread in the list, so opening one needn't wait for
    /// its first read (it reads when the list sees the thread change).
    pub background_follow: bool,
    /// Items per `thread.more`.
    pub more_page: i64,
    /// Events a follower keeps for replay (older ones force a full replay).
    pub backlog: usize,
    /// Exit after this long without clients.
    pub idle_exit: Duration,
    /// How often the signal baseline is saved at most.
    pub persist_every: Duration,
    /// Per-client outgoing queue limits.
    pub queue: QueueLimits,
    /// The remote image cache directory (`~/.cache/t3code-nvim/remote`): fetched images go here.
    pub remote_cache_dir: String,
    /// See [`OscEncoder`].
    pub osc: Option<OscEncoder>,
    /// The settle classifier.
    pub classifier: Box<dyn SettleClassifier + Send>,
    /// The lifecycle policy.
    pub policy: Box<dyn LifecyclePolicy + Send>,
}

impl<Tz: TimeZone> HubConfig<Tz> {
    /// The defaults: 2 s / 10 s list polls, 120 s projects cache, 30 s follower linger, 10 min
    /// idle exit.
    pub fn new(version: impl Into<String>, pid: u32, tz: Tz) -> HubConfig<Tz> {
        HubConfig {
            version: version.into(),
            pid,
            exe: None,
            tz,
            done_mode: DoneMode::NeedsYou,
            local_every: Duration::from_secs(2),
            remote_every: Duration::from_secs(10),
            projects_ttl: Duration::from_secs(120),
            list_limit: 100,
            history: 60,
            follower_linger: Duration::from_secs(30),
            background_follow: true,
            more_page: 50,
            backlog: 5000,
            idle_exit: Duration::from_secs(600),
            persist_every: Duration::from_secs(5),
            queue: QueueLimits::default(),
            remote_cache_dir: String::new(),
            osc: None,
            classifier: Box::new(DefaultClassifier::default()),
            policy: Box::new(DefaultPolicy::default()),
        }
    }
}

impl<Tz: TimeZone> std::fmt::Debug for HubConfig<Tz> {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("HubConfig").field("version", &self.version).field("pid", &self.pid).finish_non_exhaustive()
    }
}

pub(crate) fn dur(d: Duration) -> chrono::Duration {
    chrono::Duration::from_std(d).unwrap_or(chrono::Duration::MAX)
}

/// The daemon's brain. See the crate docs.
pub struct Hub<Tz: TimeZone = Utc> {
    pub(crate) cfg: HubConfig<Tz>,
    pub(crate) started: DateTime<Utc>,
    pub(crate) now: DateTime<Utc>,
    pub(crate) out: Vec<Effect>,
    pub(crate) next_corr: Corr,
    pub(crate) calls: HashMap<Corr, calls::InFlight>,
    pub(crate) clients: BTreeMap<ClientId, clients::Client>,
    pub(crate) envs: Vec<list::EnvPoll>,
    pub(crate) tails: HashMap<(String, String, String), Option<t3code_nvim_model::Tail>>,
    /// Open questions per `(env, thread, updatedAt)`, for rows the listing gives no count for.
    pub(crate) pending: HashMap<(String, String, String), i64>,
    /// Threads with a busy child in the listings (`t3code_nvim_model::children`).
    pub(crate) busy_parents: std::collections::HashSet<t3code_nvim_model::children::ThreadRef>,
    /// Where listed threads work (`crate::cwds`).
    pub(crate) cwds: cwds::Cwds,
    pub(crate) last_envs: Option<Vec<t3code_nvim_proto::event::EnvStatus>>,
    pub(crate) follows: BTreeMap<ThreadKey, follow::Follow>,
    pub(crate) seqs: HashMap<ThreadKey, u64>,
    pub(crate) next_gen: u64,
    pub(crate) images: images::Images,
    pub(crate) signals: signals::Signals,
    pub(crate) life: life::Life,
    pub(crate) presets: Vec<Preset>,
    pub(crate) pane_active: HashMap<u32, bool>,
    pub(crate) timers: timers::Timers,
    /// The first environment list arrived.
    pub(crate) envs_ready: bool,
    /// The last failure to read it (cleared by the next list).
    pub(crate) envs_error: Option<ErrorInfo>,
    /// Requests waiting for the list.
    pub(crate) parked: Vec<park::Parked>,
}

impl<Tz: TimeZone> Hub<Tz> {
    /// A hub with no clients and no environments yet, started at `now`.
    pub fn new(cfg: HubConfig<Tz>, now: DateTime<Utc>) -> Hub<Tz> {
        let cache = cfg.remote_cache_dir.clone();
        Hub {
            cfg,
            started: now,
            now,
            out: vec![],
            next_corr: 1,
            calls: HashMap::new(),
            clients: BTreeMap::new(),
            envs: vec![],
            tails: HashMap::new(),
            pending: HashMap::new(),
            busy_parents: Default::default(),
            cwds: Default::default(),
            last_envs: None,
            follows: BTreeMap::new(),
            seqs: HashMap::new(),
            next_gen: 1,
            images: images::Images::new(cache),
            signals: signals::Signals::default(),
            life: life::Life::default(),
            presets: t3code_nvim_model::snooze::default_presets(),
            pane_active: HashMap::new(),
            timers: timers::Timers::new(now),
            envs_ready: false,
            envs_error: None,
            parked: vec![],
        }
    }

    /// Handle one input; returns what to do, in order.
    pub fn handle(&mut self, input: Input) -> Vec<Effect> {
        // time never goes backwards inside the hub, whatever the daemon's clock does
        self.now = self.now.max(input.now);
        match input.kind {
            InputKind::ClientConnected { client } => self.client_connected(client),
            InputKind::ClientFrame { client, frame } => self.client_frame(client, frame),
            InputKind::ClientDrained { client, frames, bytes } => self.client_drained(client, frames, bytes),
            InputKind::ClientGone { client } => self.client_gone(client),
            InputKind::T3Result { corr, result } => self.t3_result(corr, result),
            InputKind::OpsResult { corr, result, files } => self.ops_result(corr, result, files),
            InputKind::OpsNote { corr, msg } => self.ops_note(corr, msg),
            InputKind::Inbox(ev) => self.inbox_event(ev),
            InputKind::Tick => self.tick(),
            InputKind::EnvsLoaded { envs } => self.envs_loaded(envs),
            InputKind::Restore { baseline, journal } => self.restore(baseline, journal),
            InputKind::ImageMap { map } => self.set_image_map(map),
            InputKind::Settings { settings } => {
                self.presets = t3code_nvim_model::snooze::presets_from_settings(&settings)
            }
            InputKind::EnvsFailed { error } => self.envs_failed(error),
            InputKind::TermSessions { keys } => self.term_sessions(keys),
            InputKind::Stop { graceful } => self.shutdown(graceful),
        }
        self.schedule();
        std::mem::take(&mut self.out)
    }

    /// Connected clients.
    pub fn client_count(&self) -> usize {
        self.clients.len()
    }

    /// Followed threads.
    pub fn followed(&self) -> Vec<ThreadKey> {
        self.follows.keys().cloned().collect()
    }

    pub(crate) fn corr(&mut self) -> Corr {
        let c = self.next_corr;
        self.next_corr += 1;
        c
    }

    /// The next `seq` for a key: per key, only ever up, across follower restarts.
    pub(crate) fn seq(&mut self, key: &ThreadKey) -> u64 {
        let s = self.seqs.entry(key.clone()).or_insert(0);
        *s += 1;
        *s
    }

    /// The key's latest `seq` (0 before any).
    pub(crate) fn head(&self, key: &ThreadKey) -> u64 {
        self.seqs.get(key).copied().unwrap_or(0)
    }

    /// The environment a key lives on; an unknown one reads as a linked machine labelled by
    /// its id (as the old bridge did).
    pub(crate) fn env_of(&self, id: &str) -> Env {
        self.envs.iter().find(|e| e.env.id == id).map(|e| e.env.clone()).unwrap_or_else(|| Env {
            id: id.to_string(),
            label: t3code_nvim_model::text::take(id, 8),
            local: false,
        })
    }

    fn inbox_event(&mut self, ev: InboxEvent) {
        match ev {
            InboxEvent::Activated(key) => self.focus(&key),
            InboxEvent::PaneGone(key) => {
                self.entry_gone(&key);
                self.signals.dismissed.insert(key);
            }
            InboxEvent::Visibility { pane_id, active } => {
                self.pane_active.insert(pane_id, active);
                self.refresh_seen();
            }
        }
    }
}

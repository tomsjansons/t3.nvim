//! t3z's pure attention engine: what a thread's state change means for an inbox.
//!
//! It knows nothing about Zellij. An inbox adapter turns each [`Attention`] into its own
//! signals (for Zellij: OSC 133 turn marks and `777;notify`; see `t3z::zellij` today and
//! `t3z-inbox-zellij` later).
//!
//! - [`on_change`] is the stateless core: previous and new [`Snapshot`] in, attentions out.
//! - [`Tracker`] keeps the previous snapshot per thread, raises one turn end per started turn,
//!   and restores from a persisted [`Baseline`] without inventing turn ends it never saw start.
//! - [`unopened`] is the board's rule for threads that have no pane of their own (they can't
//!   carry turn marks, so they only get notifications).
//!
//! The mapping (kept from the old watcher):
//! - `waiting` counts as `running`, `limited` as `needs_you` ("usage limit reached");
//! - a turn start is raised on entering running; a turn end on leaving running for done, failed,
//!   settled or idle (ok unless failed), followed in the default [`DoneMode::NeedsYou`] by a
//!   "reply ready" notification;
//! - entering needs_you raises a notification and a [`Attention::Bell`];
//! - failing without having been seen running raises a failed turn end;
//! - a finished turn with a new run id, right after a state other than running, ran entirely
//!   between two polls: it reads as coming from running.
//!
//! New rules (rev 3):
//! - while the thread is **seen** (its chat is on screen and focused) no notification or bell is
//!   raised; a single [`Attention::Clear`] takes their place. Turn starts and ends still go
//!   out: they are state marks, and dropping an end would leave the pane "working";
//! - a **snoozed** thread raises only real questions (`needs_you`, not `limited`); turn starts
//!   are dropped and turn ends and other notifications become [`Attention::Clear`].
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use t3z_model::{State, ThreadKey};

pub mod osc;

/// What the engine needs to know about a thread at one moment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Its state.
    pub state: State,
    /// T3's `latestRunId`.
    pub run_id: Option<String>,
    /// Its title, if it has one.
    pub title: Option<String>,
}

/// One thing an inbox should do for a thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attention {
    /// A turn started ("working"). `label` names it, e.g. `t3: <title>`.
    TurnStart {
        /// What the turn is.
        label: String,
    },
    /// The turn ended: done (`ok`) or failed.
    TurnEnd {
        /// It didn't fail.
        ok: bool,
    },
    /// Ask for the user: a notification.
    NeedsYou {
        /// e.g. `T3: <title>`.
        title: String,
        /// e.g. "reply ready".
        body: String,
    },
    /// An audible alert, right after a question's [`Attention::NeedsYou`].
    Bell,
    /// Drop the thread's pending attention: the user has it in view, or it is snoozed.
    Clear,
}

/// How a finished turn is reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DoneMode {
    /// A turn end plus a "reply ready" notification (the default).
    #[default]
    NeedsYou,
    /// Only the turn end (the inbox shows it as done).
    Done,
}

impl DoneMode {
    /// From the `T3Z_DONE` setting: `"done"` means [`DoneMode::Done`], anything else the default.
    pub fn parse(s: &str) -> DoneMode {
        if s == "done" {
            DoneMode::Done
        } else {
            DoneMode::NeedsYou
        }
    }
}

/// The circumstances of a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ctx {
    /// The user has the thread in view.
    pub seen: bool,
    /// The thread is snoozed.
    pub snoozed: bool,
    /// How finished turns are reported.
    pub done_mode: DoneMode,
    /// When the change was observed (recorded in the [`Baseline`]).
    pub now: DateTime<Utc>,
}

/// States as the inbox sees them: waiting is still working, limited needs you.
fn inbox(s: State) -> State {
    match s {
        State::Waiting => State::Running,
        State::Limited => State::NeedsYou,
        s => s,
    }
}

/// The previous state after the short-turn rewrite: a finished turn with a new run id, right
/// after a state other than running, ran entirely between two polls.
pub fn effective_prev(prev: Option<&Snapshot>, new: &Snapshot) -> Option<State> {
    let p = prev?;
    if !matches!(p.state, State::Running | State::Waiting)
        && matches!(new.state, State::Done | State::Failed)
        && p.run_id != new.run_id
    {
        return Some(State::Running);
    }
    Some(p.state)
}

/// The raw mapping, before the seen/snoozed rules.
fn raw(prev: Option<&Snapshot>, new: &Snapshot, done_mode: DoneMode) -> Vec<Attention> {
    let mut out = vec![];
    let title = new.title.as_deref().unwrap_or("T3 thread");
    let start = || Attention::TurnStart { label: format!("t3: {title}") };
    let notify = |body: &str| Attention::NeedsYou { title: format!("T3: {title}"), body: body.into() };
    let ask = if new.state == State::Limited { "usage limit reached" } else { "the agent is asking you a question" };
    let new_s = inbox(new.state);
    let Some(old) = effective_prev(prev, new).map(inbox) else {
        if new_s == State::Running {
            out.push(start());
        }
        return out;
    };
    if new_s == State::Running && old != State::Running {
        out.push(start());
    } else if old == State::Running && matches!(new_s, State::Done | State::Failed | State::Settled | State::Idle) {
        out.push(Attention::TurnEnd { ok: new_s != State::Failed });
        if new_s != State::Failed && done_mode != DoneMode::Done {
            out.push(notify("reply ready"));
        }
    }
    if new_s == State::NeedsYou && old != State::NeedsYou {
        out.push(notify(ask));
        out.push(Attention::Bell);
    }
    if new_s == State::Failed && old != State::Running && old != State::Failed {
        out.push(Attention::TurnEnd { ok: false });
    }
    out
}

/// What the change from `prev` (None: first sight) to `new` raises.
pub fn on_change(prev: Option<&Snapshot>, new: &Snapshot, ctx: &Ctx) -> Vec<Attention> {
    let all = raw(prev, new, ctx.done_mode);
    if !ctx.seen && !ctx.snoozed {
        return all;
    }
    let question = new.state == State::NeedsYou;
    let mut out = vec![];
    let mut cleared = false;
    for a in all {
        let keep = match &a {
            Attention::TurnStart { .. } | Attention::TurnEnd { .. } => !ctx.snoozed,
            Attention::NeedsYou { .. } | Attention::Bell => !ctx.seen && (!ctx.snoozed || question),
            Attention::Clear => false,
        };
        if keep {
            out.push(a);
        } else if !matches!(a, Attention::TurnStart { .. }) && !cleared {
            cleared = true;
            out.push(Attention::Clear);
        }
    }
    out
}

/// The board's rule for a thread without its own pane: notifications only, on a state change.
/// `prev` is the state at the board's previous refresh (None: first sight, nothing raised).
pub fn unopened(prev: Option<State>, new: &Snapshot, ctx: &Ctx) -> Vec<Attention> {
    let Some(old) = prev else { return vec![] };
    if old == new.state || ctx.seen {
        return vec![];
    }
    let title = format!("T3: {}", new.title.as_deref().unwrap_or("thread"));
    let notify = |body: &str| vec![Attention::NeedsYou { title: title.clone(), body: body.into() }];
    match new.state {
        State::NeedsYou => notify("the agent is asking you a question"),
        State::Limited if !ctx.snoozed => notify("usage limit reached"),
        State::Done | State::Failed if !ctx.snoozed && matches!(old, State::Running | State::Waiting) => {
            notify(if new.state == State::Done { "reply ready" } else { "turn failed" })
        }
        _ => vec![],
    }
}

/// One thread in a [`Baseline`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The last snapshot.
    pub snapshot: Snapshot,
    /// When it was observed.
    pub at: DateTime<Utc>,
    /// The latest turn ends already raised, so a restart doesn't raise them again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ended: Vec<Ended>,
}

/// A turn end raised for a run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    /// The run id.
    pub run: String,
    /// Whether it ended ok.
    pub ok: bool,
}

/// The last snapshot of every tracked thread: what the daemon persists so a restart compares
/// against what it knew instead of starting blind.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Baseline {
    /// Thread → last snapshot.
    pub threads: BTreeMap<ThreadKey, Entry>,
}

impl Baseline {
    /// Forget threads not observed since `before`.
    pub fn prune(&mut self, before: DateTime<Utc>) {
        self.threads.retain(|_, e| e.at >= before);
    }
}

/// How many ended run ids a [`Tracker`] remembers per thread.
pub const ENDED_RUNS: usize = 16;

#[derive(Clone, Debug, Default)]
struct Track {
    last: Option<Entry>,
    /// The latest turn ends raised, per run since its last turn start (newest last, at most
    /// [`ENDED_RUNS`]).
    ended: Vec<Ended>,
    /// The run (or no run) that was already going before a restart: its end isn't done.
    unseen_start: Option<Option<String>>,
    /// Restored and not observed since.
    restored: bool,
}

/// Per-thread memory around [`on_change`].
///
/// - One turn end per started turn: a run that ended raises no further end until a turn start
///   for it is raised again (a turn can resume under the same run id, e.g. while it waits on
///   background tasks). The one exception: a failure after an ok end of the same run still goes
///   out, as the old watcher did (Zellij then shows it failed).
/// - After [`Tracker::restore`], a turn that was already running (or that ran entirely while
///   the tracker was down) never ends as done: only failures and notifications come through
///   (rev 3, I1). An inbox can't have seen such a turn start.
#[derive(Clone, Debug, Default)]
pub struct Tracker {
    threads: BTreeMap<ThreadKey, Track>,
}

impl Tracker {
    /// An empty tracker: every thread is new.
    pub fn new() -> Tracker {
        Tracker::default()
    }

    /// A tracker that resumes from a persisted baseline.
    pub fn restore(b: Baseline) -> Tracker {
        let threads = b
            .threads
            .into_iter()
            .map(|(k, e)| {
                let busy = matches!(e.snapshot.state, State::Running | State::Waiting);
                let unseen_start = busy.then(|| e.snapshot.run_id.clone());
                let ended = e.ended.clone();
                (k, Track { last: Some(e), ended, unseen_start, restored: true })
            })
            .collect();
        Tracker { threads }
    }

    /// The baseline to persist.
    pub fn baseline(&self) -> Baseline {
        let entry = |t: &Track| Some(Entry { ended: t.ended.clone(), ..t.last.clone()? });
        Baseline { threads: self.threads.iter().filter_map(|(k, t)| Some((k.clone(), entry(t)?))).collect() }
    }

    /// The thread's last snapshot.
    pub fn last(&self, key: &ThreadKey) -> Option<&Snapshot> {
        self.threads.get(key)?.last.as_ref().map(|e| &e.snapshot)
    }

    /// Observe the thread's current snapshot; returns what to raise.
    pub fn observe(&mut self, key: &ThreadKey, new: Snapshot, ctx: &Ctx) -> Vec<Attention> {
        let t = self.threads.entry(key.clone()).or_default();
        let prev = t.last.as_ref().map(|e| &e.snapshot);
        let mut out = on_change(prev, &new, ctx);
        if out.iter().any(|a| matches!(a, Attention::TurnStart { .. })) {
            t.unseen_start = None;
            t.ended.retain(|e| Some(&e.run) != new.run_id.as_ref()); // a new turn of that run
        }
        let restored = std::mem::take(&mut t.restored);
        let run_changed = prev.map(|p| p.run_id != new.run_id).unwrap_or(true);
        out.retain(|a| match a {
            Attention::TurnEnd { ok } => {
                let before = new.run_id.as_ref().and_then(|r| t.ended.iter().find(|e| &e.run == r));
                if let Some(e) = before {
                    if !e.ok || *ok {
                        return false; // this turn already ended (only ok → failed goes through)
                    }
                }
                // a turn the tracker didn't see start doesn't end as done
                let unseen = (restored && run_changed) || t.unseen_start.as_ref() == Some(&new.run_id);
                !(*ok && unseen)
            }
            _ => true,
        });
        let end = out.iter().find_map(|a| match a {
            Attention::TurnEnd { ok } => Some(*ok),
            _ => None,
        });
        if let (Some(ok), Some(r)) = (end, &new.run_id) {
            t.ended.retain(|e| &e.run != r);
            t.ended.push(Ended { run: r.clone(), ok });
            if t.ended.len() > ENDED_RUNS {
                t.ended.remove(0);
            }
        }
        t.last = Some(Entry { snapshot: new, at: ctx.now, ended: vec![] });
        out
    }

    /// Stop tracking a thread.
    pub fn forget(&mut self, key: &ThreadKey) {
        self.threads.remove(key);
    }
}

#[cfg(test)]
mod tests;

//! t3code-nvim's lifecycle seam (rev 3, I3): what happened to a thread, why it was settled, and what
//! that means for the things t3code-nvim keeps per thread (its terminal session, its inbox notifier
//! pane, its follower).
//!
//! Three steps, each pure and each swappable:
//!
//! 1. [`diff`] turns two thread rows (as `t3_thread_list` returns them) into
//!    [`LifecycleEvent`]s. A settle gets its [`SettleCause`] from a [`SettleClassifier`].
//! 2. [`DefaultClassifier`] says [`SettleCause::ByUs`] when t3code-nvim's own [`ActionJournal`] holds a
//!    settle it sent for that thread close to `settledAt`, [`SettleCause::AutoMerge`] when there
//!    is local evidence of a merged linked PR within 10 minutes of `settledAt`, and
//!    [`SettleCause::Other`] otherwise. T3 records no reason for a settle, so this is inference.
//! 3. A [`LifecyclePolicy`] maps an event to [`Action`]s on the thread's [`Resource`]s.
//!    [`DefaultPolicy`]: a settle by us kills the terminal session and retires the notifier;
//!    any other settle keeps the session and retires the notifier; archived or gone kills both.
//!
//! The owners of the resources (inbox, terminal host, followers) only carry out actions; they
//! never decide on their own. `t3code-nvim-hub` runs [`diff`] on list updates, retires notifier panes
//! itself, and sends the terminal-session actions to the daemon, whose lifecycle sink kills
//! the thread's `t3@…` Zellij session (`t3code-nvim-term`). `t3code-nvim term-session --prune` asks the same
//! policy about sessions left over from while no daemon was watching.
//!
//! # Tuning (the quick way)
//!
//! The terminal-session verbs of [`DefaultPolicy`] come from `[lifecycle]` in
//! `~/.config/t3code-nvim/t3code-nvim.toml` (`"keep"`, `"close"` or `"kill"`):
//!
//! ```toml
//! [lifecycle]
//! on_manual_settle = "kill"   # settled from t3code-nvim: kill the thread's terminal session (default)
//! on_auto_settle = "keep"     # settled by T3 on a linked PR's merge (default: keep)
//! on_other_settle = "keep"    # settled from the phone / web app / anything else (default: keep)
//! ```
//!
//! The daemon reads it at start (`t3code_nvim_daemon::term::lifecycle_policy`); restart it
//! (`t3code-nvim ctl shutdown`) after a change. Anything beyond those verbs is code: below.
//!
//! # Extending
//!
//! **A new settle cause:** add a variant to [`SettleCause`] (it is `#[non_exhaustive]`, so
//! policies written elsewhere already have a fallback arm), recognise it in a classifier, and
//! give it a rule:
//!
//! ```
//! use t3code_nvim_lifecycle::*;
//!
//! /// Settles older than a day after the last activity: T3's `sidebarAutoSettleAfterDays`.
//! struct IdleAware(DefaultClassifier);
//! impl SettleClassifier for IdleAware {
//!     fn classify(&self, fact: &SettleFact, ctx: &SettleCtx) -> SettleCause {
//!         // e.g. look at fact.prev's updatedAt against fact.settled_at here, and return a new
//!         // `SettleCause::AutoIdle` once that variant exists
//!         self.0.classify(fact, ctx)
//!     }
//! }
//! ```
//!
//! **A new rule:** wrap or replace [`DefaultPolicy`]:
//!
//! ```
//! use t3code_nvim_lifecycle::*;
//!
//! /// Also stop following a thread once it is settled.
//! struct StopFollowing(DefaultPolicy);
//! impl LifecyclePolicy for StopFollowing {
//!     fn on(&self, ev: &LifecycleEvent, thread: &ThreadView) -> Vec<Action> {
//!         let mut out = self.0.on(ev, thread);
//!         if matches!(ev, LifecycleEvent::Settled { .. }) && thread.has(Resource::Follower) {
//!             out.push(Action { resource: Resource::Follower, verb: Verb::Close });
//!         }
//!         out
//!     }
//! }
//! ```
//!
//! **A new event:** add a [`LifecycleEvent`] variant and one small rule in [`diff`] with its own
//! test; policies that don't care return nothing for it.
mod classify;
mod diff;
mod journal;
mod policy;

pub use classify::{
    pr_evidence, DefaultClassifier, PrEvidence, PrState, SettleClassifier, SettleCtx, SettleFact, AUTO_MERGE_WINDOW,
    BY_US_WINDOW,
};
pub use diff::{diff, idle_for};
pub use journal::{ActionJournal, Issued, JournalEntry};
pub use policy::{merge_actions, Action, DefaultPolicy, LifecyclePolicy, Resource, ThreadView, Verb};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Why a thread was settled, as far as t3code-nvim can tell.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettleCause {
    /// t3code-nvim sent the settle itself (it is in the [`ActionJournal`]).
    ByUs,
    /// T3 settled it because a linked PR was merged.
    ///
    /// Trade-off: the thread row only lists open PRs, so a PR that leaves that list (without
    /// being unlinked) counts as merge evidence ([`PrState::MergedOrClosed`]) even though it
    /// may have been closed. T3 only auto-settles on merge, so a close that lands within the
    /// window of a settle is rare, and the cost of a misread is only a kept terminal session.
    AutoMerge,
    /// Another client, an idle rule, or anything t3code-nvim can't tell apart.
    Other,
}

/// Something that happened to a thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LifecycleEvent {
    /// It was settled.
    Settled {
        /// Why, as inferred.
        cause: SettleCause,
        /// T3's `settledAt`.
        at: Option<DateTime<Utc>>,
    },
    /// It was unsettled.
    Unsettled,
    /// It was archived.
    Archived,
    /// It was snoozed (or its snooze moved).
    Snoozed {
        /// When it wakes.
        until: Option<DateTime<Utc>>,
    },
    /// Its snooze ended or was removed.
    Unsnoozed,
    /// It is no longer listed (deleted, or archived on a server that hides archived threads).
    Gone,
    /// A turn started.
    TurnStarted,
    /// A turn ended.
    TurnEnded {
        /// It didn't fail.
        ok: bool,
    },
    /// Nothing has happened in it for this long.
    IdleFor(Duration),
}

/// A thread's `settled`/`settledAt` changed to settled.
pub(crate) fn settled_at(row: &t3code_nvim_model::Obj) -> Option<DateTime<Utc>> {
    use t3code_nvim_model::Get;
    t3code_nvim_model::time::parse_iso(row.s("settledAt"))
}

#[cfg(test)]
mod tests;

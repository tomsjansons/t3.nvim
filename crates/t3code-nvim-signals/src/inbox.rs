//! The data the hub and an inbox exchange (the `t3code-nvim-inbox` seam), kept here so the hub, which
//! depends only on pure crates, can name it without seeing the `Inbox` trait.
//!
//! - [`InboxEntry`]: what an entry shows (the hub sends it on track and on every change);
//! - [`InboxContext`]: where the inbox lives, as the connected clients' hellos tell it (the
//!   Zellij session, the main Neovim's pane, the inbox home pane, each notifier pane);
//! - [`InboxEvent`]: what the inbox reports back.
use std::collections::{BTreeMap, BTreeSet};
use t3code_nvim_model::{State, ThreadKey};

/// How long after a daemon start a busy thread's old entry (its notifier pane) gets to
/// reconnect before the hub makes a new one. An inbox's own startup cleanup of leftover
/// entries must wait longer than this.
pub const READOPT_GRACE_SECS: i64 = 20;

/// What a thread's inbox entry shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxEntry {
    /// The thread's title.
    pub title: String,
    /// Its state.
    pub state: State,
    /// The machine's label, for a thread on a linked machine (`None` on this one).
    pub machine: Option<String>,
    /// The thread's short tag ([`ThreadKey::tag`]), how leftover entries are recognised.
    pub tag: String,
}

/// Where the inbox lives, from the clients' hellos. The hub sends a new one whenever it
/// changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InboxContext {
    /// The Zellij session of the `inbox` client (else of the `main` one); `None` when no such
    /// client is connected, and the Zellij inbox stays idle.
    pub session: Option<String>,
    /// The `main` Neovim's pane in that session (where a jump bounces back to).
    pub main_pane: Option<u32>,
    /// The inbox home pane (`t3code-nvim inbox-pane`) in that session.
    pub home_pane: Option<u32>,
    /// Panes in that session whose clients report `viewing` (Neovims): the inbox tells the hub
    /// whether each one's tab is on screen ([`InboxEvent::Visibility`]).
    pub viewers: BTreeSet<u32>,
    /// The notifier panes whose `pane` clients said hello for each thread, in that session, in
    /// hello order: the first is the thread's entry (it gets the escapes), any others are
    /// duplicates to close.
    pub panes: BTreeMap<ThreadKey, Vec<u32>>,
}

/// What an inbox reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InboxEvent {
    /// The user picked the thread's entry: focus it in `main`.
    Activated(ThreadKey),
    /// The thread's entry is gone without the hub asking (the user closed its pane, or the
    /// inbox made room): it is untracked until its next turn start or question.
    PaneGone(ThreadKey),
    /// The tab holding the Zellij pane `pane_id` became active or inactive. A client whose
    /// hello names that pane counts as on screen only while its tab is active.
    Visibility {
        /// `ZELLIJ_PANE_ID` as the client's hello gave it.
        pane_id: u32,
        /// Its tab is the active one.
        active: bool,
    },
}

/// What an inbox can do, for whoever wants to adapt to it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InboxCaps {
    /// One entry per thread (Zellij: a notifier pane each).
    pub per_thread_entries: bool,
    /// A finished turn shows as done only after a minimum duration (Zellij: 10 s since the
    /// pane's `133;C`).
    pub done_needs_duration: bool,
    /// It reports [`InboxEvent::Activated`].
    pub activation: bool,
}

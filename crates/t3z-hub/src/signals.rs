//! The signal engine: one `t3z_signals::Tracker` for every thread, fed by list rows and by
//! followers alike, plus the seen calculus and the single OSC recipient per key.
//!
//! - **Most recent wins.** A list read can finish after a follower read that saw a newer
//!   state; each observation carries the row's `updatedAt`, and one older than the last one
//!   observed for that key is ignored. The tracker itself keeps one turn end per run id.
//! - **Subagents** are never tracked.
//! - **Tracking.** A thread gets an inbox entry ([`crate::Effect::InboxTrack`]) on its first
//!   turn start, question or failure; until then other signals for it are dropped (a turn end
//!   can't show as done without its pane's earlier turn start anyway). After the user closed
//!   its entry, only a new turn start or a question brings it back. After a restart, threads
//!   the baseline saw busy count as tracked (the inbox re-adopts their entries).
//! - **Seen.** A key is seen while some client shows it (`viewing{key, focused: true}`) in a
//!   tab that is active (clients without Zellij info always count as active). Becoming seen
//!   sends [`crate::Effect::InboxSeen`]; while seen, notifications become `Clear`.
//! - **OSC recipient** (transitional layout, rev 3 C6): exactly one client per key gets
//!   `osc` events: the first `thread.open{osc: true}` (or a `pane` client that said hello for
//!   that key), handed to the next claimant when it closes.
use crate::io::{Effect, Persist};
use crate::{ClientId, Hub};
use chrono::{DateTime, TimeZone, Utc};
use std::collections::{BTreeSet, HashMap, HashSet};
use t3z_lifecycle::ActionJournal;
use t3z_model::list::is_snoozed;
use t3z_model::time::parse_iso;
use t3z_model::{thread_state, Get, Obj, State, ThreadKey};
use t3z_proto::event::Osc;
use t3z_proto::Event;
use t3z_signals::{Attention, Baseline, Ctx, Snapshot, Tracker};

/// The signal engine's state.
#[derive(Debug, Default)]
pub(crate) struct Signals {
    pub tracker: Tracker,
    /// The `updatedAt` of the last observation per key.
    last_at: HashMap<ThreadKey, DateTime<Utc>>,
    /// Keys with an inbox entry.
    pub tracked: HashSet<ThreadKey>,
    /// Keys whose entry the user closed: only a new turn or a question brings it back.
    pub dismissed: HashSet<ThreadKey>,
    /// Keys seen right now.
    pub seen: BTreeSet<ThreadKey>,
    /// OSC claimants per key, in claim order; the first one receives.
    osc: HashMap<ThreadKey, Vec<ClientId>>,
    /// The baseline changed since it was last persisted.
    pub dirty: bool,
}

impl<Tz: TimeZone> Hub<Tz> {
    /// Observe a normalized thread row (from a listing or a follower).
    pub(crate) fn observe_row(&mut self, key: &ThreadKey, row: &Obj) {
        if row.st("relationshipToParent") == "subagent" {
            return;
        }
        let now = self.now;
        if let Some(at) = parse_iso(row.s("updatedAt")) {
            match self.signals.last_at.get(key) {
                Some(last) if at < *last => return, // older news than what we have
                _ => drop(self.signals.last_at.insert(key.clone(), at)),
            }
        }
        let state = State::parse(row.st("state")).unwrap_or_else(|| thread_state(row));
        let snap = Snapshot { state, run_id: row.s("latestRunId").map(String::from), title: row.s("title").map(String::from) };
        if self.signals.tracker.last(key) == Some(&snap) {
            return;
        }
        let ctx = Ctx { seen: self.signals.seen.contains(key), snoozed: is_snoozed(row, now), done_mode: self.cfg.done_mode, now };
        let atts = self.signals.tracker.observe(key, snap, &ctx);
        self.signals.dirty = true;
        let label = format!("t3: {}", row.s("title").unwrap_or("T3 thread"));
        for a in atts {
            self.raise(key, &label, a);
        }
    }

    fn raise(&mut self, key: &ThreadKey, label: &str, a: Attention) {
        self.osc_send(key, &a);
        let opens = match &a {
            Attention::TurnStart { .. } | Attention::NeedsYou { .. } => true,
            Attention::TurnEnd { ok: false } => !self.signals.dismissed.contains(key),
            _ => false,
        };
        if !self.signals.tracked.contains(key) {
            if !opens {
                return;
            }
            self.signals.dismissed.remove(key);
            self.signals.tracked.insert(key.clone());
            let label = match &a {
                Attention::TurnStart { label } => label.clone(),
                _ => label.to_string(),
            };
            self.out.push(Effect::InboxTrack { key: key.clone(), label });
        }
        self.out.push(Effect::InboxSignal { key: key.clone(), attention: a });
    }

    /// Work out which keys are seen; tell the inbox about the newly seen ones.
    pub(crate) fn refresh_seen(&mut self) {
        let mut now_seen = BTreeSet::new();
        for c in self.clients.values() {
            let (Some(k), true) = (&c.viewing, c.focused) else { continue };
            let active = c.hello().and_then(|h| h.zellij.as_ref()).and_then(|z| self.pane_active.get(&z.pane_id)).copied().unwrap_or(true);
            if active {
                now_seen.insert(k.clone());
            }
        }
        for k in now_seen.difference(&self.signals.seen) {
            self.out.push(Effect::InboxSeen { key: k.clone() });
        }
        self.signals.seen = now_seen;
    }

    /// A client asks to be the key's OSC recipient.
    pub(crate) fn osc_claim(&mut self, key: &ThreadKey, client: ClientId) {
        let q = self.signals.osc.entry(key.clone()).or_default();
        if !q.contains(&client) {
            q.push(client);
        }
    }

    /// A client gives up the key's OSC role (the next claimant takes over).
    pub(crate) fn osc_release(&mut self, key: &ThreadKey, client: ClientId) {
        if let Some(q) = self.signals.osc.get_mut(key) {
            q.retain(|c| *c != client);
            if q.is_empty() {
                self.signals.osc.remove(key);
            }
        }
    }

    /// A client gives up every OSC role.
    pub(crate) fn osc_forget_client(&mut self, client: ClientId) {
        self.signals.osc.retain(|_, q| {
            q.retain(|c| *c != client);
            !q.is_empty()
        });
    }

    /// The key's OSC recipient, if any.
    pub(crate) fn osc_recipient(&self, key: &ThreadKey) -> Option<ClientId> {
        self.signals.osc.get(key).and_then(|q| q.first().copied())
    }

    fn osc_send(&mut self, key: &ThreadKey, a: &Attention) {
        let Some(client) = self.osc_recipient(key) else { return };
        let Some(enc) = &self.cfg.osc else { return };
        let data = enc(a);
        for d in data {
            let seq = self.seq(key);
            self.notify(client, Event::Osc(Osc { key: key.clone(), seq, data: d }));
        }
    }

    /// Resume from a persisted baseline and journal.
    pub(crate) fn restore(&mut self, baseline: Baseline, journal: ActionJournal) {
        // threads that were busy had an entry before the restart (the inbox re-adopts it)
        for (k, e) in &baseline.threads {
            if matches!(e.snapshot.state, State::Running | State::Waiting | State::NeedsYou | State::Limited) {
                self.signals.tracked.insert(k.clone());
            }
        }
        self.signals.tracker = Tracker::restore(baseline);
        self.signals.last_at.clear();
        self.life.journal = journal;
    }

    /// Persist the baseline now (pruned to a week).
    pub(crate) fn persist_baseline(&mut self) {
        let mut b = self.signals.tracker.baseline();
        b.prune(self.now - chrono::Duration::days(7));
        self.signals.dirty = false;
        self.timers.persisted_at = Some(self.now);
        self.out.push(Effect::Persist(Persist::Baseline(b)));
    }
}

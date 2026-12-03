//! The signal engine: one `t3code_nvim_signals::Tracker` for every thread, fed by list rows and by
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
//! - **OSC recipient** (rev 3 C5/C6): a key's `osc` events go to its notifier pane, the
//!   `pane` client that said hello for that key (the first of them, if there are several; the
//!   next one takes over when it goes). Attentions raised before the pane connects (it is being
//!   created, or re-adopted after a restart) wait for it, at most [`PENDING_CAP`] per key.
//! - **Re-adoption.** After a restart, threads the baseline saw busy keep their entries: their
//!   panes reconnect and say hello. Until then (for [`READOPT_GRACE`]) their attentions wait
//!   for the pane instead of creating a new entry.
//! - **Context.** The inbox learns where it lives from the hellos ([`InboxContext`]): sent
//!   whenever it changes.
use crate::io::{Effect, InboxContext, InboxEntry, Persist};
use crate::{ClientId, Hub};
use chrono::{DateTime, TimeZone, Utc};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use t3code_nvim_lifecycle::ActionJournal;
use t3code_nvim_model::list::is_snoozed;
use t3code_nvim_model::time::parse_iso;
use t3code_nvim_model::{thread_state, Get, Obj, State, ThreadKey};
use t3code_nvim_proto::event::Osc;
use t3code_nvim_proto::request::Role;
use t3code_nvim_proto::Event;
use t3code_nvim_signals::{Attention, Baseline, Ctx, Snapshot, Tracker};

/// Attentions kept per key while its notifier pane isn't connected.
pub const PENDING_CAP: usize = 32;

/// How long after a start a busy thread's pane gets to reconnect before a new one is made.
pub const READOPT_GRACE: chrono::Duration = chrono::Duration::seconds(t3code_nvim_signals::inbox::READOPT_GRACE_SECS);

/// The signal engine's state.
#[derive(Debug, Default)]
pub(crate) struct Signals {
    pub tracker: Tracker,
    /// The `updatedAt` of the last observation per key.
    pub last_at: HashMap<ThreadKey, DateTime<Utc>>,
    /// Keys with an inbox entry.
    pub tracked: HashSet<ThreadKey>,
    /// Keys whose entry the user closed: only a new turn or a question brings it back.
    pub dismissed: HashSet<ThreadKey>,
    /// Keys seen right now.
    pub seen: BTreeSet<ThreadKey>,
    /// Pane clients per key, in hello order; the first one receives `osc`.
    osc: HashMap<ThreadKey, Vec<ClientId>>,
    /// Attentions waiting for the key's pane to connect.
    pending: HashMap<ThreadKey, VecDeque<Attention>>,
    /// Keys that were busy at the restart, whose panes may still reconnect.
    readopt: HashSet<ThreadKey>,
    /// The entry last sent per tracked key.
    entries: HashMap<ThreadKey, InboxEntry>,
    /// The context last sent.
    context: Option<InboxContext>,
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
        let own = State::parse(row.st("state")).unwrap_or_else(|| thread_state(row));
        let state = t3code_nvim_model::children::roll_up(own, self.child_busy(key));
        let snap =
            Snapshot { state, run_id: row.s("latestRunId").map(String::from), title: row.s("title").map(String::from) };
        if self.signals.tracker.last(key) == Some(&snap) {
            return;
        }
        let ctx = Ctx {
            seen: self.signals.seen.contains(key),
            snoozed: is_snoozed(row, now),
            done_mode: self.cfg.done_mode,
            now,
        };
        let atts = self.signals.tracker.observe(key, snap, &ctx);
        self.signals.dirty = true;
        let entry = self.entry_for(key, row, state);
        for a in atts {
            self.raise(key, &entry, a);
        }
        if self.signals.tracked.contains(key) && self.signals.entries.get(key) != Some(&entry) {
            self.signals.entries.insert(key.clone(), entry.clone());
            self.out.push(Effect::InboxUpdate { key: key.clone(), entry });
        }
    }

    /// What a thread's inbox entry shows.
    fn entry_for(&self, key: &ThreadKey, row: &Obj, state: State) -> InboxEntry {
        let env = self.env_of(key.env());
        let title = row.s("title").filter(|t| !t.trim().is_empty()).unwrap_or("untitled").to_string();
        InboxEntry { title, state, machine: (!env.local).then_some(env.label), tag: key.tag() }
    }

    /// When the re-adoption grace ends, if a pane is still awaited.
    pub(crate) fn readopt_deadline(&self) -> Option<DateTime<Utc>> {
        (!self.signals.readopt.is_empty()).then(|| self.started + READOPT_GRACE)
    }

    /// Past the grace, busy threads whose panes didn't come back get a new entry if something
    /// worth showing waits for them (it goes to the new pane); the others are forgotten.
    pub(crate) fn readopt_tick(&mut self) {
        if self.readopt_deadline().is_none_or(|t| t > self.now) {
            return;
        }
        for key in std::mem::take(&mut self.signals.readopt) {
            let pending = self.signals.pending.get(&key);
            let worth = pending.is_some_and(|q| {
                q.iter().any(|a| {
                    matches!(
                        a,
                        Attention::NeedsYou { .. } | Attention::TurnStart { .. } | Attention::TurnEnd { ok: false }
                    )
                })
            });
            match self.signals.entries.get(&key).cloned() {
                Some(entry) if worth && !self.signals.dismissed.contains(&key) => {
                    self.signals.tracked.insert(key.clone());
                    self.out.push(Effect::InboxTrack { key, entry });
                }
                _ => {
                    self.signals.pending.remove(&key);
                    self.signals.entries.remove(&key);
                }
            }
        }
    }

    fn raise(&mut self, key: &ThreadKey, entry: &InboxEntry, a: Attention) {
        let opens = match &a {
            Attention::TurnStart { .. } | Attention::NeedsYou { .. } => true,
            Attention::TurnEnd { ok: false } => !self.signals.dismissed.contains(key),
            _ => false,
        };
        let waiting = self.signals.readopt.contains(key);
        if waiting {
            self.signals.entries.insert(key.clone(), entry.clone());
        }
        if !self.signals.tracked.contains(key) && !waiting {
            if !opens {
                return;
            }
            self.signals.dismissed.remove(key);
            self.signals.tracked.insert(key.clone());
            self.signals.entries.insert(key.clone(), entry.clone());
            self.out.push(Effect::InboxTrack { key: key.clone(), entry: entry.clone() });
        }
        self.osc_send(key, &a);
        if self.signals.tracked.contains(key) {
            self.out.push(Effect::InboxSignal { key: key.clone(), attention: a });
        }
    }

    /// Work out which keys are seen; tell the inbox about the newly seen ones.
    pub(crate) fn refresh_seen(&mut self) {
        let mut now_seen = BTreeSet::new();
        for c in self.clients.values() {
            let (Some(k), true) = (&c.viewing, c.focused) else { continue };
            let active = c
                .hello()
                .and_then(|h| h.zellij.as_ref())
                .and_then(|z| self.pane_active.get(&z.pane_id))
                .copied()
                .unwrap_or(true);
            if active {
                now_seen.insert(k.clone());
            }
        }
        for k in now_seen.difference(&self.signals.seen) {
            self.out.push(Effect::InboxSeen { key: k.clone() });
        }
        self.signals.seen = now_seen;
    }

    /// Work out where the inbox lives; tell it when that changed.
    pub(crate) fn refresh_context(&mut self) {
        let in_zellij = |role: Role| {
            self.clients
                .values()
                .filter(move |c| c.role() == Some(role) && !c.closing)
                .filter_map(|c| c.hello()?.zellij.clone())
        };
        let session = in_zellij(Role::Inbox).next().or_else(|| in_zellij(Role::Main).next()).map(|z| z.session);
        let mut ctx = InboxContext { session: session.clone(), ..Default::default() };
        if let Some(sess) = &session {
            let here = |role: Role| in_zellij(role).filter(|z| &z.session == sess).map(|z| z.pane_id);
            ctx.main_pane = here(Role::Main).next();
            ctx.home_pane = here(Role::Inbox).next();
            ctx.viewers = here(Role::Main).chain(here(Role::Aux)).collect();
            for (key, q) in &self.signals.osc {
                let panes: Vec<u32> = q
                    .iter()
                    .filter_map(|c| self.clients.get(c)?.hello()?.zellij.clone())
                    .filter(|z| &z.session == sess)
                    .map(|z| z.pane_id)
                    .collect();
                if !panes.is_empty() {
                    ctx.panes.insert(key.clone(), panes);
                }
            }
        }
        if self.signals.context.as_ref() != Some(&ctx) {
            self.signals.context = Some(ctx.clone());
            self.out.push(Effect::InboxContext(ctx));
            // another session may give waiting keys a recipient
            let waiting: Vec<ThreadKey> = self.signals.pending.keys().cloned().collect();
            for k in waiting {
                self.flush_pending(&k);
            }
        }
    }

    /// A notifier pane said hello for the key: it is the key's entry, and a claimant of its
    /// OSC role (see [`Hub::osc_recipient`]). Call [`Hub::flush_pending`] once the context is
    /// refreshed.
    pub(crate) fn pane_hello(&mut self, key: &ThreadKey, client: ClientId) {
        self.signals.readopt.remove(key);
        self.signals.dismissed.remove(key);
        self.signals.tracked.insert(key.clone());
        let q = self.signals.osc.entry(key.clone()).or_default();
        if !q.contains(&client) {
            q.push(client);
        }
    }

    /// Attentions waiting for the key's pane go out, if it has a recipient now. The inbox
    /// hears them too (a re-adopted entry's state), and a key on screen is seen again.
    pub(crate) fn flush_pending(&mut self, key: &ThreadKey) {
        if self.osc_recipient(key).is_none() {
            return;
        }
        let waiting: Vec<Attention> = self.signals.pending.remove(key).map(Vec::from).unwrap_or_default();
        for a in &waiting {
            self.osc_send(key, a);
            self.out.push(Effect::InboxSignal { key: key.clone(), attention: a.clone() });
        }
        if self.signals.seen.contains(key) && !waiting.is_empty() {
            // what just landed is already on screen
            self.out.push(Effect::InboxSeen { key: key.clone() });
        }
    }

    /// A client is gone: its pane claims go.
    pub(crate) fn osc_forget_client(&mut self, client: ClientId) {
        self.signals.osc.retain(|_, q| {
            q.retain(|c| *c != client);
            !q.is_empty()
        });
    }

    /// The key's entry is gone (retired, or closed by the user).
    pub(crate) fn entry_gone(&mut self, key: &ThreadKey) {
        self.signals.tracked.remove(key);
        self.signals.pending.remove(key);
        self.signals.entries.remove(key);
        self.signals.readopt.remove(key);
    }

    /// The key's OSC recipient: its first pane client in the inbox's session (with no session
    /// known, its first pane client), if any.
    pub(crate) fn osc_recipient(&self, key: &ThreadKey) -> Option<ClientId> {
        let q = self.signals.osc.get(key)?;
        let Some(sess) = self.signals.context.as_ref().and_then(|c| c.session.as_deref()) else {
            return q.first().copied();
        };
        q.iter()
            .find(|c| {
                let z = self.clients.get(c).and_then(|c| c.hello()).and_then(|h| h.zellij.as_ref());
                z.is_some_and(|z| z.session == sess)
            })
            .copied()
    }

    /// Every key's OSC recipient (for checks).
    #[doc(hidden)]
    pub fn osc_recipients(&self) -> Vec<(ThreadKey, ClientId)> {
        self.signals.osc.keys().filter_map(|k| Some((k.clone(), self.osc_recipient(k)?))).collect()
    }

    /// Attentions waiting for a key's pane (for checks).
    #[doc(hidden)]
    pub fn osc_pending(&self, key: &ThreadKey) -> usize {
        self.signals.pending.get(key).map_or(0, |q| q.len())
    }

    /// Send an attention's escapes to the key's pane, or keep it until the pane connects.
    fn osc_send(&mut self, key: &ThreadKey, a: &Attention) {
        let Some(client) = self.osc_recipient(key) else {
            if self.signals.tracked.contains(key) || self.signals.readopt.contains(key) {
                let q = self.signals.pending.entry(key.clone()).or_default();
                if matches!(a, Attention::Clear) {
                    // nothing to notify about any more
                    q.retain(|x| !matches!(x, Attention::NeedsYou { .. } | Attention::Bell));
                } else {
                    q.push_back(a.clone());
                }
                while q.len() > PENDING_CAP {
                    q.pop_front();
                }
            }
            return;
        };
        let Some(enc) = &self.cfg.osc else { return };
        let data = enc(a);
        for d in data {
            let seq = self.seq(key);
            self.notify(client, Event::Osc(Osc { key: key.clone(), seq, data: d }));
        }
    }

    /// Resume from a persisted baseline and journal.
    pub(crate) fn restore(&mut self, baseline: Baseline, journal: ActionJournal) {
        // threads that were busy had an entry before the restart: its pane reconnects
        for (k, e) in &baseline.threads {
            if matches!(e.snapshot.state, State::Running | State::Waiting | State::NeedsYou | State::Limited)
                && !self.signals.tracked.contains(k)
            {
                self.signals.readopt.insert(k.clone());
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

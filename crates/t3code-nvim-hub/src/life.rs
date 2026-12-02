//! Lifecycle (rev 3, I3): on every list refresh, `t3code_nvim_lifecycle::diff` per thread, the
//! configured classifier and policy, and the resulting effects.
//!
//! - A thread missing from a listing proves nothing unless the listing was complete. When the
//!   listing covered every thread (all states, under the row limit), a missing thread is
//!   `Gone`. When it was complete but only active threads (or hit the limit), the hub asks
//!   for the thread itself (`t3_thread_read`, one item) to tell a settle from a deletion:
//!   two `not_found` answers in a row make it `Gone`. A row that was already settled and
//!   missing from an active-only listing is explained by the filter and simply forgotten.
//!   A partial listing (a fetch error, or threads an older server couldn't return) changes
//!   nothing.
//! - Settles t3code-nvim sent are in the [`ActionJournal`], so they classify as `ByUs`.
//! - The hub carries out actions on resources it owns (the notifier pane becomes
//!   `InboxRetire`); the rest go out as [`crate::Effect::Lifecycle`] (the terminal session,
//!   for threads the daemon says have one: [`crate::InputKind::TermSessions`]).
use crate::calls::Call;
use crate::io::{Effect, ErrorInfo, Lane, Persist};
use crate::Hub;
use chrono::TimeZone;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use t3code_nvim_lifecycle::{
    diff, merge_actions, Action, ActionJournal, LifecycleEvent, Resource, SettleCtx, ThreadView, Verb,
};
use t3code_nvim_model::{norm, obj, Get, Obj, ThreadKey};
use t3code_nvim_proto::ErrorKind;

/// The lifecycle state.
#[derive(Debug, Default)]
pub(crate) struct Life {
    pub journal: ActionJournal,
    /// The rows of each env's last listing (what `diff` compares against).
    pub known: HashMap<String, HashMap<ThreadKey, Obj>>,
    /// Rows missing from a listing whose fate is being asked for.
    pub confirming: HashSet<ThreadKey>,
    /// How many confirms in a row said "not found" (two make it gone).
    pub not_found: HashMap<ThreadKey, u32>,
    /// The threads that have a terminal session (the daemon's list, plus sessions opened since).
    pub term_keys: HashSet<ThreadKey>,
}

/// Consecutive "not found" answers before a missing thread counts as gone (one could be a
/// server mid-restart or a relay hiccup).
const NOT_FOUND_TWICE: u32 = 2;

/// How a listing relates to the env's threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Coverage {
    /// Every thread, all states: a missing one is gone.
    Exhaustive,
    /// Every thread the filter allows (active only, or the newest `limit`): ask about missing ones.
    Filtered,
    /// Not every thread could be read: missing ones are left alone.
    Partial,
}

impl<Tz: TimeZone> Hub<Tz> {
    /// A fresh listing of `env`: diff it against the last one.
    /// `all`: the listing included settled threads.
    pub(crate) fn lifecycle_listing(&mut self, env: &str, rows: &[Obj], coverage: Coverage, all: bool) {
        let prev = self.life.known.remove(env).unwrap_or_default();
        let mut next: HashMap<ThreadKey, Obj> = HashMap::new();
        for r in rows {
            let Ok(k) = ThreadKey::of(r) else { continue };
            next.insert(k, r.clone());
        }
        for (k, new) in &next {
            if let Some(p) = prev.get(k) {
                let evs = self.diff_one(k, Some(p), Some(new), true);
                self.apply_lifecycle(k, evs);
            }
        }
        for (k, p) in prev {
            if next.contains_key(&k) {
                continue;
            }
            match coverage {
                Coverage::Exhaustive => {
                    let evs = self.diff_one(&k, Some(&p), None, true);
                    self.apply_lifecycle(&k, evs);
                }
                // settled before, and the listing leaves settled threads out: nothing to ask
                Coverage::Filtered if !all && p.b("settled") => {}
                Coverage::Filtered => {
                    if self.life.confirming.insert(k.clone()) {
                        let args = json!({"environmentId": k.env(), "threadId": k.thread(), "view": "activity",
                                          "afterPosition": 0, "limit": 1, "maxCharsPerItem": 400});
                        let call = Call::Confirm { env: env.to_string(), key: k.clone() };
                        self.call_t3(env, "t3_thread_read", args, crate::calls::TIMEOUT, Lane::Poll, call);
                    }
                    next.insert(k, p); // still known until the answer comes
                }
                Coverage::Partial => {
                    next.insert(k, p);
                }
            }
        }
        self.life.known.insert(env.to_string(), next);
    }

    /// The answer about a row missing from a listing.
    pub(crate) fn confirm_result(&mut self, env: &str, key: ThreadKey, result: Result<Obj, ErrorInfo>) {
        self.life.confirming.remove(&key);
        let Some(prev) = self.life.known.get(env).and_then(|m| m.get(&key)).cloned() else { return };
        match result {
            Ok(d) => {
                let e = self.env_of(env);
                let row = norm(&obj(d.get("thread").cloned().unwrap_or_default()), &e);
                if row.s("threadId").is_none() {
                    return;
                }
                self.life.not_found.remove(&key);
                self.observe_row(&key, &row);
                let evs = self.diff_one(&key, Some(&prev), Some(&row), true);
                self.apply_lifecycle(&key, evs);
                // off the list (settled, or past the limit): forget it until it shows again
                if let Some(m) = self.life.known.get_mut(env) {
                    m.remove(&key);
                }
            }
            Err(e) if e.kind == ErrorKind::NotFound => {
                let n = self.life.not_found.entry(key.clone()).or_insert(0);
                *n += 1;
                if *n < NOT_FOUND_TWICE {
                    return; // ask again after the next listing
                }
                self.life.not_found.remove(&key);
                let evs = self.diff_one(&key, Some(&prev), None, true);
                self.apply_lifecycle(&key, evs);
                if let Some(m) = self.life.known.get_mut(env) {
                    m.remove(&key);
                }
            }
            Err(_) => {} // couldn't tell (transport, a tool failure): ask again after the next listing
        }
    }

    fn diff_one(&self, key: &ThreadKey, prev: Option<&Obj>, new: Option<&Obj>, complete: bool) -> Vec<LifecycleEvent> {
        let ctx = SettleCtx { journal: &self.life.journal, evidence: &[] };
        diff(key, prev, new, complete, self.now, self.cfg.classifier.as_ref(), &ctx)
    }

    /// Ask the policy about each event and carry out the merged decision.
    pub(crate) fn apply_lifecycle(&mut self, key: &ThreadKey, evs: Vec<LifecycleEvent>) {
        if evs.is_empty() {
            return;
        }
        let mut resources = vec![];
        if self.life.term_keys.contains(key) {
            resources.push(Resource::TermSession);
        }
        if self.signals.tracked.contains(key) {
            resources.push(Resource::NotifierPane);
        }
        if self.follows.contains_key(key) {
            resources.push(Resource::Follower);
        }
        let view = ThreadView { key: key.clone(), resources };
        let actions = merge_actions(evs.iter().flat_map(|e| self.cfg.policy.on(e, &view)));
        let mut theirs: Vec<Action> = vec![];
        for a in actions {
            match (a.resource, a.verb) {
                (Resource::NotifierPane, Verb::Close | Verb::Kill) => {
                    self.entry_gone(key);
                    self.out.push(Effect::InboxRetire { key: key.clone() });
                }
                (Resource::NotifierPane, Verb::Keep) => {}
                // a follower ends when the last client showing it closes it (plus the linger)
                (Resource::Follower, _) => {}
                (Resource::TermSession, Verb::Close | Verb::Kill) => {
                    self.life.term_keys.remove(key);
                    theirs.push(a);
                }
                _ => theirs.push(a),
            }
        }
        if evs.contains(&LifecycleEvent::Gone) {
            self.forget_thread(key);
        }
        if !theirs.is_empty() {
            self.out.push(Effect::Lifecycle { key: key.clone(), actions: theirs });
        }
    }

    /// A thread is gone: drop what the hub kept about it. Its `seq` stays while a follower or a
    /// client still knows the key (a seq must never go back for them).
    fn forget_thread(&mut self, key: &ThreadKey) {
        self.signals.tracker.forget(key);
        self.signals.dirty = true;
        self.signals.dismissed.remove(key);
        self.signals.last_at.remove(key);
        self.life.not_found.remove(key);
        let ks = key.to_string();
        let known = self.follows.contains_key(key)
            || self.clients.values().any(|c| c.last_seq.contains_key(&ks) || c.threads.contains_key(key));
        if !known {
            self.seqs.remove(key);
        }
    }

    /// Record a settle t3code-nvim is about to send; returns its time.
    pub(crate) fn journal_settle(&mut self, key: &ThreadKey) -> chrono::DateTime<chrono::Utc> {
        let now = self.now;
        self.life.journal.prune(now - chrono::Duration::days(1));
        self.life.journal.settled(key.clone(), now);
        self.out.push(Effect::Persist(Persist::Journal(self.life.journal.clone())));
        now
    }

    /// Take back a settle that failed.
    pub(crate) fn unjournal_settle(&mut self, key: &ThreadKey, at: chrono::DateTime<chrono::Utc>) {
        let before = self.life.journal.entries.len();
        self.life
            .journal
            .entries
            .retain(|e| !(&e.key == key && e.at == at && e.action == t3code_nvim_lifecycle::Issued::Settle));
        if self.life.journal.entries.len() != before {
            self.out.push(Effect::Persist(Persist::Journal(self.life.journal.clone())));
        }
    }
}

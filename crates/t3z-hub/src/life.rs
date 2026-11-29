//! Lifecycle (rev 3, I3): on every list refresh, `t3z_lifecycle::diff` per thread, the
//! configured classifier and policy, and the resulting effects.
//!
//! - A thread missing from a listing proves nothing unless the listing was complete. When the
//!   listing covered every thread (all states, under the row limit), a missing thread is
//!   `Gone`. When it was complete but only active threads (or hit the limit), the hub asks
//!   for the thread itself (`t3_thread_read`, one item) to tell a settle from a deletion.
//!   A partial listing (a fetch error, or threads an older server couldn't return) changes
//!   nothing.
//! - Settles t3z sent are in the [`ActionJournal`], so they classify as `ByUs`.
//! - The hub carries out actions on resources it owns (the notifier pane becomes
//!   `InboxRetire`); the rest go out as [`crate::Effect::Lifecycle`].
use crate::calls::Call;
use crate::io::{Effect, ErrorInfo, Lane, Persist};
use crate::Hub;
use chrono::TimeZone;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use t3z_lifecycle::{diff, merge_actions, ActionJournal, Action, LifecycleEvent, Resource, SettleCtx, ThreadView, Verb};
use t3z_model::{norm, obj, Get, Obj, ThreadKey};
use t3z_proto::ErrorKind;

/// The lifecycle state.
#[derive(Debug, Default)]
pub(crate) struct Life {
    pub journal: ActionJournal,
    /// The rows of each env's last listing (what `diff` compares against).
    pub known: HashMap<String, HashMap<ThreadKey, Obj>>,
    /// Rows missing from a listing whose fate is being asked for.
    pub confirming: HashSet<ThreadKey>,
}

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
    pub(crate) fn lifecycle_listing(&mut self, env: &str, rows: &[Obj], coverage: Coverage) {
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
                self.observe_row(&key, &row);
                let evs = self.diff_one(&key, Some(&prev), Some(&row), true);
                self.apply_lifecycle(&key, evs);
                // off the list (settled, or past the limit): forget it until it shows again
                if let Some(m) = self.life.known.get_mut(env) {
                    m.remove(&key);
                }
            }
            Err(e) if matches!(e.kind, ErrorKind::T3 | ErrorKind::NotFound) && !e.mismatch => {
                let evs = self.diff_one(&key, Some(&prev), None, true);
                self.apply_lifecycle(&key, evs);
                if let Some(m) = self.life.known.get_mut(env) {
                    m.remove(&key);
                }
            }
            Err(_) => {} // couldn't tell: ask again after the next listing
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
        // TODO(08): the terminal host reports which threads have a session; until then every
        // thread may have one and the daemon ignores actions on sessions that don't exist
        let mut resources = vec![Resource::TermSession];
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
                    self.signals.tracked.remove(key);
                    self.out.push(Effect::InboxRetire { key: key.clone() });
                }
                (Resource::NotifierPane, Verb::Keep) => {}
                // a follower ends when the last client showing it closes it (plus the linger)
                (Resource::Follower, _) => {}
                _ => theirs.push(a),
            }
        }
        if evs.contains(&LifecycleEvent::Gone) {
            self.signals.tracker.forget(key);
            self.signals.dirty = true;
        }
        if !theirs.is_empty() {
            self.out.push(Effect::Lifecycle { key: key.clone(), actions: theirs });
        }
    }

    /// Record a settle t3z is about to send.
    pub(crate) fn journal_settle(&mut self, key: &ThreadKey) {
        let now = self.now;
        self.life.journal.prune(now - chrono::Duration::days(1));
        self.life.journal.settled(key.clone(), now);
        self.out.push(Effect::Persist(Persist::Journal(self.life.journal.clone())));
    }
}

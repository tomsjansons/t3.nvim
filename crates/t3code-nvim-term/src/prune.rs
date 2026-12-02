//! `t3code-nvim term-session --prune`: the lifecycle policy, applied to sessions left over.
//!
//! The daemon kills a session when it *sees* the thread change (a settle t3code-nvim made, by the
//! default policy). Sessions whose threads changed while no daemon was watching are found
//! here: each `t3@…` session's thread is read once, turned into the [`LifecycleEvent`] it
//! would have been, and the same [`LifecyclePolicy`] decides.
//!
//! What a single reading can tell: archived → `Archived`; settled → `Settled` with cause
//! `ByUs` when t3code-nvim's action journal holds that settle (the journal keeps a day), else
//! `Other` (a linked PR's merge can't be seen after the fact, so `AutoMerge` never comes
//! from here); not found → `Gone` (the caller reads twice, a moment apart, before it says
//! [`Seen::NotFound`]). A thread that couldn't be read is left alone.
use t3code_nvim_lifecycle::{
    Action, ActionJournal, Issued, LifecycleEvent, LifecyclePolicy, Resource, SettleCause, ThreadView, Verb,
    BY_US_WINDOW,
};
use t3code_nvim_model::{Get, Obj, ThreadKey};

/// What reading a session's thread found.
#[derive(Clone, Debug, PartialEq)]
pub enum Seen {
    /// Its row.
    Row(Obj),
    /// T3 says it doesn't exist (twice in a row).
    NotFound,
    /// It couldn't be read (why).
    Unknown(String),
}

/// The event a single reading amounts to, if any.
pub fn event_for(key: &ThreadKey, seen: &Seen, journal: &ActionJournal) -> Option<LifecycleEvent> {
    match seen {
        Seen::NotFound => Some(LifecycleEvent::Gone),
        Seen::Unknown(_) => None,
        Seen::Row(r) if r.b("archived") || r.s("archivedAt").is_some() => Some(LifecycleEvent::Archived),
        Seen::Row(r) if r.b("settled") => {
            let at = t3code_nvim_model::time::parse_iso(r.s("settledAt"));
            let ours = at.is_some_and(|at| journal.issued_near(key, Issued::Settle, at, BY_US_WINDOW));
            Some(LifecycleEvent::Settled { cause: if ours { SettleCause::ByUs } else { SettleCause::Other }, at })
        }
        Seen::Row(_) => None,
    }
}

/// What the policy says about the session of a thread in this state: `Keep` unless an event
/// leads to `Close` or `Kill` (both mean: kill the session).
pub fn decide(
    policy: &dyn LifecyclePolicy,
    key: &ThreadKey,
    seen: &Seen,
    journal: &ActionJournal,
) -> (Option<LifecycleEvent>, Verb) {
    let Some(ev) = event_for(key, seen, journal) else { return (None, Verb::Keep) };
    let view = ThreadView { key: key.clone(), resources: vec![Resource::TermSession] };
    let verb = policy
        .on(&ev, &view)
        .into_iter()
        .filter(|a: &Action| a.resource == Resource::TermSession)
        .map(|a| a.verb)
        .max()
        .unwrap_or(Verb::Keep);
    (Some(ev), verb)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use serde_json::json;
    use t3code_nvim_lifecycle::DefaultPolicy;
    use t3code_nvim_model::obj;

    fn key() -> ThreadKey {
        ThreadKey::new("E", "t").unwrap()
    }

    #[test]
    fn the_default_policy_on_leftovers() {
        let p = DefaultPolicy::default();
        let mut j = ActionJournal::new();
        let at = Utc.with_ymd_and_hms(2026, 11, 29, 12, 0, 0).unwrap();
        let settled = Seen::Row(obj(json!({"settled": true, "settledAt": "2026-11-29T12:00:30Z"})));
        assert_eq!(decide(&p, &key(), &settled, &j).1, Verb::Keep, "settled elsewhere: kept");
        j.settled(key(), at);
        let (ev, v) = decide(&p, &key(), &settled, &j);
        assert!(matches!(ev, Some(LifecycleEvent::Settled { cause: SettleCause::ByUs, .. })));
        assert_eq!(v, Verb::Kill, "settled by t3code-nvim: killed");
        assert_eq!(decide(&p, &key(), &Seen::NotFound, &j).1, Verb::Kill, "gone");
        assert_eq!(
            decide(&p, &key(), &Seen::Row(obj(json!({"archivedAt": "2026-11-29T12:00:00Z"}))), &j).1,
            Verb::Kill,
            "archived"
        );
        assert_eq!(decide(&p, &key(), &Seen::Row(obj(json!({"status": "running"}))), &j), (None, Verb::Keep), "active");
        assert_eq!(decide(&p, &key(), &Seen::Unknown("relay down".into()), &j), (None, Verb::Keep), "unreadable");
    }

    #[test]
    fn a_tuned_policy_decides() {
        let p = DefaultPolicy { on_other_settle: Verb::Kill, ..DefaultPolicy::default() };
        let settled = Seen::Row(obj(json!({"settled": true})));
        assert_eq!(decide(&p, &key(), &settled, &ActionJournal::new()).1, Verb::Kill);
    }
}

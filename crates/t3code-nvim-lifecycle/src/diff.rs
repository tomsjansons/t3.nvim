//! Lifecycle events from thread row changes. One small rule per event.
use crate::classify::{SettleClassifier, SettleCtx, SettleFact};
use crate::{settled_at, LifecycleEvent};
use chrono::{DateTime, Utc};
use std::time::Duration;
use t3code_nvim_model::list::is_snoozed;
use t3code_nvim_model::time::parse_iso;
use t3code_nvim_model::{thread_state, Get, Obj, State, ThreadKey};

fn state(row: &Obj) -> State {
    State::parse(row.st("state")).unwrap_or_else(|| thread_state(row))
}

fn busy(s: State) -> bool {
    matches!(s, State::Running | State::Waiting)
}

fn archived(row: &Obj) -> bool {
    row.b("archived") || row.s("archivedAt").is_some()
}

/// What changed between two sightings of a thread's row. `prev: None` is a first sighting
/// (nothing is reported); `new: None` means the thread is missing from the latest listing.
///
/// `listing_complete` says whether that listing covered every thread of the environment (all
/// pages read, no error). A row missing from a failed or partial listing proves nothing, so
/// [`LifecycleEvent::Gone`] (which kills resources under [`crate::DefaultPolicy`]) is only
/// reported when it is true.
pub fn diff(
    key: &ThreadKey,
    prev: Option<&Obj>,
    new: Option<&Obj>,
    listing_complete: bool,
    now: DateTime<Utc>,
    classifier: &dyn SettleClassifier,
    ctx: &SettleCtx,
) -> Vec<LifecycleEvent> {
    let Some(prev) = prev else { return vec![] };
    let Some(new) = new else {
        return if listing_complete { vec![LifecycleEvent::Gone] } else { vec![] };
    };
    let mut out = vec![];
    if archived(new) && !archived(prev) {
        out.push(LifecycleEvent::Archived);
    }
    turn(prev, new, &mut out);
    match (prev.b("settled"), new.b("settled")) {
        (false, true) => {
            let at = settled_at(new);
            let fact = SettleFact { key, prev, new, settled_at: at, observed_at: now };
            out.push(LifecycleEvent::Settled { cause: classifier.classify(&fact, ctx), at });
        }
        (true, false) => out.push(LifecycleEvent::Unsettled),
        _ => {}
    }
    let until = |r: &Obj| parse_iso(r.s("snoozedUntil"));
    match (is_snoozed(prev, now), is_snoozed(new, now)) {
        (false, true) => out.push(LifecycleEvent::Snoozed { until: until(new) }),
        (true, true) if until(prev) != until(new) => out.push(LifecycleEvent::Snoozed { until: until(new) }),
        (true, false) => out.push(LifecycleEvent::Unsnoozed),
        _ => {}
    }
    out
}

/// Turn starts and ends, the same reading as the inbox's: waiting is still working, and a
/// finished turn with a new run id seen after a quiet state ran between two sightings.
fn turn(prev: &Obj, new: &Obj, out: &mut Vec<LifecycleEvent>) {
    let (a, b) = (state(prev), state(new));
    let new_run = prev.s("latestRunId") != new.s("latestRunId");
    let ended = |s: State| matches!(s, State::Done | State::Failed | State::Idle | State::Settled);
    if !busy(a) && busy(b) {
        out.push(LifecycleEvent::TurnStarted);
    } else if busy(a) && ended(b) {
        out.push(LifecycleEvent::TurnEnded { ok: b != State::Failed });
    } else if !busy(a) && matches!(b, State::Done | State::Failed) && new_run {
        out.push(LifecycleEvent::TurnStarted);
        out.push(LifecycleEvent::TurnEnded { ok: b != State::Failed });
    }
}

/// How long a quiet thread has been idle (since its `updatedAt`), for idle rules. `None` while a
/// turn runs or when the row has no time.
pub fn idle_for(row: &Obj, now: DateTime<Utc>) -> Option<LifecycleEvent> {
    if busy(state(row)) {
        return None;
    }
    let d = (now - parse_iso(row.s("updatedAt"))?).to_std().ok()?;
    Some(LifecycleEvent::IdleFor(Duration::from_secs(d.as_secs())))
}

//! Which threads the list shows, and in what order.
use crate::json::{Get, Obj};
use crate::state::state_order;
use crate::time::parse_iso;
use chrono::{DateTime, Utc};

/// Snoozed until after `now` (T3's `snoozedUntil`).
pub fn is_snoozed(t: &Obj, now: DateTime<Utc>) -> bool {
    parse_iso(t.s("snoozedUntil")).map(|d| d > now).unwrap_or(false)
}

/// Whether the list shows a normalized row. Subagents never are: they belong to their parent
/// thread (as in T3's sidebar). `show_all` shows every other row; otherwise settled threads are
/// hidden, and so are snoozed ones unless they need you or are running.
pub fn shows(t: &Obj, show_all: bool, now: DateTime<Utc>) -> bool {
    if t.st("relationshipToParent") == "subagent" {
        return false;
    }
    if show_all {
        return true;
    }
    let state = t.st("state");
    if is_snoozed(t, now) && state != "needs_you" && state != "running" {
        return false;
    }
    state != "settled"
}

/// The rows the list shows, in state order and newest first within a state. Rows without a
/// parseable `updatedAt` count as updated `now`. The sort is stable.
pub fn visible(threads: Vec<Obj>, show_all: bool, now: DateTime<Utc>) -> Vec<Obj> {
    let mut out: Vec<Obj> = threads.into_iter().filter(|t| shows(t, show_all, now)).collect();
    out.sort_by_key(|t| (state_order(t.st("state")), -(parse_iso(t.s("updatedAt")).unwrap_or(now).timestamp_millis())));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::obj;
    use proptest::prelude::*;
    use serde_json::json;

    fn now() -> DateTime<Utc> {
        parse_iso(Some("2026-01-10T12:00:00Z")).unwrap()
    }

    fn row(state: &str, upd: &str) -> Obj {
        obj(json!({"state": state, "updatedAt": upd, "title": format!("{state}@{upd}")}))
    }

    #[test]
    fn hides_and_orders() {
        let mut snoozed = row("done", "2026-01-10T11:00:00Z");
        snoozed.insert("snoozedUntil".into(), "2026-01-11T00:00:00Z".into());
        let mut snoozed_ask = row("needs_you", "2026-01-10T11:00:00Z");
        snoozed_ask.insert("snoozedUntil".into(), "2026-01-11T00:00:00Z".into());
        let mut woke = row("idle", "2026-01-10T11:00:00Z");
        woke.insert("snoozedUntil".into(), "2026-01-10T00:00:00Z".into());
        let mut sub = row("running", "2026-01-10T11:00:00Z");
        sub.insert("relationshipToParent".into(), "subagent".into());
        let rows = vec![
            row("done", "2026-01-09T00:00:00Z"),
            row("done", "2026-01-10T00:00:00Z"),
            row("settled", "2026-01-10T00:00:00Z"),
            snoozed,
            snoozed_ask,
            woke,
            sub,
            row("running", "bad"),
        ];
        let titles = |v: Vec<Obj>| v.iter().map(|t| t.st("state").to_string()).collect::<Vec<_>>();
        let vis = visible(rows.clone(), false, now());
        assert_eq!(titles(vis.clone()), ["needs_you", "done", "done", "running", "idle"]);
        assert_eq!(vis[1].st("updatedAt"), "2026-01-10T00:00:00Z");
        assert_eq!(visible(rows, true, now()).len(), 7, "all but the subagent");
    }

    proptest! {
        #[test]
        fn visible_is_sorted_and_a_subset(
            spec in prop::collection::vec((0usize..9, 0i64..100_000, any::<bool>()), 0..30),
            show_all in any::<bool>(),
        ) {
            let names = ["needs_you", "limited", "failed", "done", "running", "waiting", "idle", "settled", "weird"];
            let rows: Vec<Obj> = spec.iter().enumerate().map(|(i, (s, mins, snz))| {
                let upd = now() - chrono::Duration::minutes(*mins);
                let mut r = obj(json!({"state": names[*s], "updatedAt": upd.to_rfc3339(), "i": i}));
                if *snz { r.insert("snoozedUntil".into(), (now() + chrono::Duration::hours(1)).to_rfc3339().into()); }
                r
            }).collect();
            let vis = visible(rows.clone(), show_all, now());
            prop_assert!(vis.len() <= rows.len());
            prop_assert!(vis.iter().all(|t| shows(t, show_all, now())));
            for w in vis.windows(2) {
                let (a, b) = (state_order(w[0].st("state")), state_order(w[1].st("state")));
                prop_assert!(a <= b);
                if a == b {
                    prop_assert!(w[0].st("updatedAt") >= w[1].st("updatedAt"));
                }
            }
            prop_assert_eq!(visible(vis.clone(), show_all, now()), vis);
        }
    }
}

//! Which threads the list shows, and in what order.
use crate::json::{Get, Obj};
use crate::state::{state_order, style};
use crate::time::parse_iso;
use chrono::{DateTime, Utc};

/// Snoozed until after `now` (T3's `snoozedUntil`).
pub fn is_snoozed(t: &Obj, now: DateTime<Utc>) -> bool {
    parse_iso(t.s("snoozedUntil")).map(|d| d > now).unwrap_or(false)
}

/// Whether the list shows a normalized row. `show_all` shows everything; otherwise subagents
/// and settled threads are hidden, and so are snoozed ones unless they need you or are running
/// (as T3's sidebar does).
pub fn shows(t: &Obj, show_all: bool, now: DateTime<Utc>) -> bool {
    if show_all {
        return true;
    }
    if t.st("relationshipToParent") == "subagent" {
        return false;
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

// The nvim list (nvim/lua/t3/list.lua) groups the same way in Lua, by these labels; the old
// board groups inline in `Board::draw` until chunk 07 deletes it.
/// The list's groups: (label, index range into `rows`) for each run of rows sharing a style label.
pub fn groups(rows: &[Obj]) -> Vec<(&'static str, std::ops::Range<usize>)> {
    let mut out: Vec<(&'static str, std::ops::Range<usize>)> = vec![];
    for (i, t) in rows.iter().enumerate() {
        let label = style(t.st("state")).label;
        match out.last_mut() {
            Some((l, r)) if *l == label => r.end = i + 1,
            _ => out.push((label, i..i + 1)),
        }
    }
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
        assert_eq!(visible(rows, true, now()).len(), 8);
        let g = groups(&vis);
        assert_eq!(g.iter().map(|(l, r)| (*l, r.len())).collect::<Vec<_>>(), [("needs you", 1), ("done", 2), ("working", 1), ("idle", 1)]);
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

use super::*;
use proptest::prelude::*;
use serde_json::{json, Value};
use t3code_nvim_model::{obj, Obj, ThreadKey};

fn key() -> ThreadKey {
    ThreadKey::new("e1", "t1").unwrap()
}

fn t(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

fn row(v: Value) -> Obj {
    let mut base = obj(json!({"threadId": "t1", "status": "completed", "latestRunId": "r1", "settled": false,
        "pullRequests": [], "pullRequestCount": 0, "openPullRequestCount": 0, "updatedAt": "2026-11-29T11:00:00Z"}));
    base.extend(obj(v));
    base
}

fn pr(n: i64) -> Value {
    json!({"host": "github.com", "repository": "o/r", "number": n, "url": "u", "source": "agent", "state": "open", "watching": false, "watchStartedAt": null})
}

const SETTLED_AT: &str = "2026-11-29T12:00:00.000Z";

fn settle_events(prev: Obj, new: Obj, journal: &ActionJournal, evidence: &[PrEvidence]) -> Vec<LifecycleEvent> {
    let ctx = SettleCtx { journal, evidence };
    diff(&key(), Some(&prev), Some(&new), true, t("2026-11-29T12:00:30Z"), &DefaultClassifier::default(), &ctx)
}

fn settled(v: Value) -> Obj {
    let mut r = row(json!({"settled": true, "settledAt": SETTLED_AT}));
    r.extend(obj(v));
    r
}

fn cause(evs: &[LifecycleEvent]) -> Option<SettleCause> {
    evs.iter().find_map(|e| match e {
        LifecycleEvent::Settled { cause, .. } => Some(*cause),
        _ => None,
    })
}

#[test]
fn settle_by_us_from_the_journal() {
    let mut j = ActionJournal::new();
    j.settled(key(), t("2026-11-29T11:59:58Z"));
    assert_eq!(cause(&settle_events(row(json!({})), settled(json!({})), &j, &[])), Some(SettleCause::ByUs));
    // another thread's settle, or one long ago, doesn't count
    let mut j = ActionJournal::new();
    j.settled(ThreadKey::new("e1", "t2").unwrap(), t("2026-11-29T11:59:58Z"));
    j.settled(key(), t("2026-11-29T11:00:00Z"));
    assert_eq!(cause(&settle_events(row(json!({})), settled(json!({})), &j, &[])), Some(SettleCause::Other));
    j.prune(t("2026-11-29T11:30:00Z"));
    assert_eq!(j.entries.len(), 1);
}

#[test]
fn settle_after_a_merge_is_auto_merge() {
    let j = ActionJournal::new();
    let prev = row(json!({"pullRequests": [pr(7)], "pullRequestCount": 1, "openPullRequestCount": 1}));
    // the PR left the open list together with the settle, and wasn't unlinked
    let new = settled(json!({"pullRequests": [], "pullRequestCount": 1, "openPullRequestCount": 0}));
    assert_eq!(cause(&settle_events(prev.clone(), new, &j, &[])), Some(SettleCause::AutoMerge));
    // unlinked instead: not a merge
    let new = settled(json!({"pullRequests": [], "pullRequestCount": 0, "openPullRequestCount": 0}));
    assert_eq!(cause(&settle_events(prev.clone(), new, &j, &[])), Some(SettleCause::Other));
    // an earlier observation of the merge, within 10 minutes
    let seen = |at: &str| PrEvidence {
        key: key(),
        repository: "o/r".into(),
        number: 7,
        state: PrState::Merged,
        observed_at: t(at),
    };
    let plain = settled(json!({}));
    assert_eq!(
        cause(&settle_events(row(json!({})), plain.clone(), &j, &[seen("2026-11-29T11:52:00Z")])),
        Some(SettleCause::AutoMerge)
    );
    assert_eq!(
        cause(&settle_events(row(json!({})), plain.clone(), &j, &[seen("2026-11-29T11:40:00Z")])),
        Some(SettleCause::Other)
    );
    let open = PrEvidence { state: PrState::Open, ..seen("2026-11-29T11:59:00Z") };
    assert_eq!(cause(&settle_events(row(json!({})), plain, &j, &[open])), Some(SettleCause::Other));
}

#[test]
fn journal_wins_over_merge_evidence() {
    let mut j = ActionJournal::new();
    j.settled(key(), t("2026-11-29T12:00:01Z"));
    let ev = [PrEvidence {
        key: key(),
        repository: "o/r".into(),
        number: 7,
        state: PrState::Merged,
        observed_at: t(SETTLED_AT),
    }];
    assert_eq!(cause(&settle_events(row(json!({})), settled(json!({})), &j, &ev)), Some(SettleCause::ByUs));
}

#[test]
fn pr_evidence_needs_the_open_count_to_drop() {
    let prev = row(
        json!({"pullRequests": [pr(1), pr(2), pr(3), pr(4), pr(5)], "pullRequestCount": 6, "openPullRequestCount": 6}),
    );
    // #1 fell off the 5-entry preview because a sixth one moved up: still open
    let new = row(
        json!({"pullRequests": [pr(6), pr(2), pr(3), pr(4), pr(5)], "pullRequestCount": 6, "openPullRequestCount": 6}),
    );
    assert!(pr_evidence(&key(), Some(&prev), &new, t(SETTLED_AT)).iter().all(|e| e.state == PrState::Open));
    let new =
        row(json!({"pullRequests": [pr(2), pr(3), pr(4), pr(5)], "pullRequestCount": 6, "openPullRequestCount": 5}));
    let ev = pr_evidence(&key(), Some(&prev), &new, t(SETTLED_AT));
    assert!(ev.iter().any(|e| e.number == 1 && e.state == PrState::MergedOrClosed));
}

#[test]
fn diff_rules() {
    let j = ActionJournal::new();
    let ctx = SettleCtx { journal: &j, evidence: &[] };
    let now = t("2026-11-29T12:00:30Z");
    let d =
        |a: Value, b: Value| diff(&key(), Some(&row(a)), Some(&row(b)), true, now, &DefaultClassifier::default(), &ctx);
    use LifecycleEvent::*;
    assert_eq!(diff(&key(), None, Some(&row(json!({}))), true, now, &DefaultClassifier::default(), &ctx), vec![]);
    assert_eq!(diff(&key(), Some(&row(json!({}))), None, true, now, &DefaultClassifier::default(), &ctx), vec![Gone]);
    // missing from a failed or partial listing: nothing is known
    assert_eq!(diff(&key(), Some(&row(json!({}))), None, false, now, &DefaultClassifier::default(), &ctx), vec![]);
    assert_eq!(d(json!({}), json!({})), vec![]);
    assert_eq!(d(json!({"settled": true}), json!({})), vec![Unsettled]);
    assert_eq!(d(json!({}), json!({"archived": true})), vec![Archived]);
    assert_eq!(
        d(json!({}), json!({"snoozedUntil": "2026-11-29T18:00:00Z"})),
        vec![Snoozed { until: Some(t("2026-11-29T18:00:00Z")) }]
    );
    assert_eq!(
        d(json!({"snoozedUntil": "2026-11-29T18:00:00Z"}), json!({"snoozedUntil": "2026-11-30T09:00:00Z"})),
        vec![Snoozed { until: Some(t("2026-11-30T09:00:00Z")) }]
    );
    assert_eq!(d(json!({"snoozedUntil": "2026-11-29T18:00:00Z"}), json!({"snoozedUntil": null})), vec![Unsnoozed]);
    // a snooze that already passed is no snooze
    assert_eq!(d(json!({}), json!({"snoozedUntil": "2026-11-29T08:00:00Z"})), vec![]);
    assert_eq!(d(json!({"status": "idle"}), json!({"status": "running"})), vec![TurnStarted]);
    assert_eq!(d(json!({"status": "running"}), json!({"status": "completed"})), vec![TurnEnded { ok: true }]);
    assert_eq!(d(json!({"status": "running"}), json!({"status": "failed"})), vec![TurnEnded { ok: false }]);
    assert_eq!(
        d(json!({"latestRunId": "r1"}), json!({"latestRunId": "r2"})),
        vec![TurnStarted, TurnEnded { ok: true }]
    );
    assert_eq!(
        d(json!({"status": "running"}), json!({"status": "completed", "settled": true, "settledAt": SETTLED_AT})),
        vec![TurnEnded { ok: true }, Settled { cause: SettleCause::Other, at: Some(t(SETTLED_AT)) }]
    );
}

#[test]
fn idle_for_counts_from_updated_at() {
    let r = row(json!({}));
    assert_eq!(
        idle_for(&r, t("2026-11-29T12:00:00Z")),
        Some(LifecycleEvent::IdleFor(std::time::Duration::from_secs(3600)))
    );
    assert_eq!(idle_for(&row(json!({"status": "running"})), t("2026-11-29T12:00:00Z")), None);
}

fn view(rs: &[Resource]) -> ThreadView {
    ThreadView { key: key(), resources: rs.to_vec() }
}

#[test]
fn default_policy() {
    use Resource::*;
    use Verb::*;
    let all = view(&[TermSession, NotifierPane, Follower]);
    let p = DefaultPolicy::default();
    let a = |resource, verb| Action { resource, verb };
    let settled = |cause| LifecycleEvent::Settled { cause, at: None };
    assert_eq!(p.on(&settled(SettleCause::ByUs), &all), vec![a(TermSession, Kill), a(NotifierPane, Close)]);
    assert_eq!(p.on(&settled(SettleCause::AutoMerge), &all), vec![a(TermSession, Keep), a(NotifierPane, Close)]);
    assert_eq!(p.on(&settled(SettleCause::Other), &all), vec![a(TermSession, Keep), a(NotifierPane, Close)]);
    assert_eq!(p.on(&LifecycleEvent::Archived, &all), vec![a(TermSession, Kill), a(NotifierPane, Kill)]);
    assert_eq!(p.on(&LifecycleEvent::Gone, &view(&[NotifierPane])), vec![a(NotifierPane, Kill)]);
    assert_eq!(p.on(&LifecycleEvent::TurnStarted, &all), vec![]);
}

#[test]
fn tuned_default_policy() {
    use Resource::*;
    use Verb::*;
    let all = view(&[TermSession, NotifierPane]);
    let a = |resource, verb| Action { resource, verb };
    let settled = |cause| LifecycleEvent::Settled { cause, at: None };
    // `[lifecycle]` in t3code-nvim.toml deserializes straight into the policy
    let p: DefaultPolicy =
        serde_json::from_value(json!({"on_manual_settle": "keep", "on_auto_settle": "kill"})).unwrap();
    assert_eq!(p, DefaultPolicy { on_manual_settle: Keep, on_auto_settle: Kill, on_other_settle: Keep });
    assert_eq!(p.on(&settled(SettleCause::ByUs), &all), vec![a(TermSession, Keep), a(NotifierPane, Close)]);
    assert_eq!(p.on(&settled(SettleCause::AutoMerge), &all), vec![a(TermSession, Kill), a(NotifierPane, Close)]);
    assert_eq!(serde_json::from_value::<DefaultPolicy>(json!({})).unwrap(), DefaultPolicy::default());
    assert!(serde_json::from_value::<DefaultPolicy>(json!({"on_manual_settle": "explode"})).is_err());
    assert!(serde_json::from_value::<DefaultPolicy>(json!({"on_typo": "kill"})).is_err(), "unknown keys are refused");
}

#[test]
fn merging_keeps_the_strongest_verb() {
    use Resource::*;
    use Verb::*;
    let a = |resource, verb| Action { resource, verb };
    let merged = merge_actions([
        a(TermSession, Keep),
        a(NotifierPane, Close),
        a(TermSession, Kill),
        a(NotifierPane, Keep),
        a(Follower, Keep),
    ]);
    assert_eq!(merged, vec![a(TermSession, Kill), a(NotifierPane, Close), a(Follower, Keep)]);
    assert_eq!(merge_actions([]), vec![]);
}

#[test]
fn journal_round_trips() {
    let mut j = ActionJournal::new();
    j.settled(key(), t(SETTLED_AT));
    let s = serde_json::to_string(&j).unwrap();
    assert_eq!(serde_json::from_str::<ActionJournal>(&s).unwrap(), j);
}

fn arb_event() -> impl Strategy<Value = LifecycleEvent> {
    use LifecycleEvent::*;
    prop_oneof![
        prop::sample::select(vec![SettleCause::ByUs, SettleCause::AutoMerge, SettleCause::Other])
            .prop_map(|cause| Settled { cause, at: None }),
        Just(Unsettled),
        Just(Archived),
        Just(Snoozed { until: None }),
        Just(Unsnoozed),
        Just(Gone),
        Just(TurnStarted),
        any::<bool>().prop_map(|ok| TurnEnded { ok }),
        (0u64..1_000_000).prop_map(|s| IdleFor(std::time::Duration::from_secs(s))),
    ]
}

fn arb_status() -> impl Strategy<Value = Value> {
    prop::sample::select(vec!["idle", "running", "completed", "failed", "waiting"]).prop_map(Value::from)
}

proptest! {
    #[test]
    fn policy_acts_only_on_present_resources_once(ev in arb_event(), rs in prop::sample::subsequence(vec![Resource::TermSession, Resource::NotifierPane, Resource::Follower], 0..=3)) {
        let v = view(&rs);
        let out = DefaultPolicy::default().on(&ev, &v);
        let mut seen = std::collections::HashSet::new();
        for a in out {
            prop_assert!(v.has(a.resource));
            let r = a.resource;
            prop_assert!(seen.insert(r), "{:?} twice", r);
        }
    }

    #[test]
    fn diff_is_total_and_quiet_on_no_change(status in arb_status(), settled: bool, run in prop::option::of(0u8..3), status2 in arb_status(), settled2: bool, run2 in prop::option::of(0u8..3)) {
        let j = ActionJournal::new();
        let ctx = SettleCtx { journal: &j, evidence: &[] };
        let now = t("2026-11-29T12:00:30Z");
        let a = row(json!({"status": status, "settled": settled, "latestRunId": run.map(|r| format!("r{r}"))}));
        let b = row(json!({"status": status2, "settled": settled2, "latestRunId": run2.map(|r| format!("r{r}"))}));
        prop_assert!(diff(&key(), Some(&a), Some(&a), true, now, &DefaultClassifier::default(), &ctx).is_empty());
        let evs = diff(&key(), Some(&a), Some(&b), true, now, &DefaultClassifier::default(), &ctx);
        let settles = evs.iter().filter(|e| matches!(e, LifecycleEvent::Settled { .. } | LifecycleEvent::Unsettled)).count();
        prop_assert!(settles <= 1);
        prop_assert_eq!(settled != settled2, settles == 1);
    }
}

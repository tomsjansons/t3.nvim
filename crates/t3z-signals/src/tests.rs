use super::*;
use proptest::prelude::*;
use State::*;

fn snap(state: State, run: Option<&str>) -> Snapshot {
    Snapshot { state, run_id: run.map(String::from), title: Some("Fix it".into()) }
}

fn now() -> DateTime<Utc> {
    "2026-11-29T12:00:00Z".parse().unwrap()
}

fn ctx() -> Ctx {
    Ctx { seen: false, snoozed: false, done_mode: DoneMode::NeedsYou, now: now() }
}

fn start() -> Attention {
    Attention::TurnStart { label: "t3: Fix it".into() }
}

fn notify(body: &str) -> Attention {
    Attention::NeedsYou { title: "T3: Fix it".into(), body: body.into() }
}

fn end(ok: bool) -> Attention {
    Attention::TurnEnd { ok }
}

type Sighting = (State, Option<&'static str>);

const ASK: &str = "the agent is asking you a question";

#[test]
fn table() {
    let r1 = Some("r1");
    let r2 = Some("r2");
    #[rustfmt::skip]
    let cases: Vec<(Option<Sighting>, Sighting, Vec<Attention>)> = vec![
        // first sight: only a running turn is raised
        (None, (Running, r1), vec![start()]),
        (None, (Waiting, r1), vec![start()]),
        (None, (NeedsYou, r1), vec![]),
        (None, (Done, r1), vec![]),
        (None, (Failed, r1), vec![]),
        // turns
        (Some((Idle, None)), (Running, r1), vec![start()]),
        (Some((Done, r1)), (Running, r2), vec![start()]),
        (Some((Running, r1)), (Waiting, r1), vec![]),
        (Some((Running, r1)), (Done, r1), vec![end(true), notify("reply ready")]),
        (Some((Waiting, r1)), (Done, r1), vec![end(true), notify("reply ready")]),
        (Some((Running, r1)), (Idle, r1), vec![end(true), notify("reply ready")]),
        (Some((Running, r1)), (Settled, r1), vec![end(true), notify("reply ready")]),
        (Some((Running, r1)), (Failed, r1), vec![end(false)]),
        // questions and limits
        (Some((Running, r1)), (NeedsYou, r1), vec![notify(ASK), Attention::Bell]),
        (Some((Running, r1)), (Limited, r1), vec![notify("usage limit reached"), Attention::Bell]),
        (Some((NeedsYou, r1)), (Limited, r1), vec![]),
        (Some((NeedsYou, r1)), (Running, r1), vec![start()]),
        (Some((NeedsYou, r1)), (Done, r1), vec![]),
        // failures seen without the run
        (Some((Idle, None)), (Failed, r1), vec![end(false)]), // short turn
        (Some((Done, r1)), (Failed, r1), vec![end(false)]),
        (Some((Failed, r1)), (Failed, r1), vec![]),
        // a short turn between two polls
        (Some((Done, r1)), (Done, r2), vec![end(true), notify("reply ready")]),
        (Some((NeedsYou, r1)), (Failed, r2), vec![end(false)]),
        (Some((Done, r1)), (Done, r1), vec![]),
        (Some((Settled, r1)), (Settled, r1), vec![]),
    ];
    for (prev, new, want) in cases {
        let prev = prev.map(|(s, r)| snap(s, r));
        let new = snap(new.0, new.1);
        assert_eq!(on_change(prev.as_ref(), &new, &ctx()), want, "{prev:?} -> {new:?}");
    }
}

#[test]
fn done_mode_done_drops_reply_ready() {
    let c = Ctx { done_mode: DoneMode::Done, ..ctx() };
    assert_eq!(on_change(Some(&snap(Running, Some("r"))), &snap(Done, Some("r")), &c), vec![end(true)]);
    assert_eq!(DoneMode::parse("done"), DoneMode::Done);
    assert_eq!(DoneMode::parse("needs-you"), DoneMode::NeedsYou);
}

#[test]
fn seen_clears_instead() {
    let c = Ctx { seen: true, ..ctx() };
    let r = Some("r");
    // the turn marks stay (the pane must not stay "working"); the notifications go
    assert_eq!(on_change(Some(&snap(Running, r)), &snap(Done, r), &c), vec![end(true), Attention::Clear]);
    assert_eq!(on_change(Some(&snap(Running, r)), &snap(Failed, r), &c), vec![end(false)]);
    assert_eq!(on_change(Some(&snap(Running, r)), &snap(NeedsYou, r), &c), vec![Attention::Clear]);
    assert_eq!(on_change(Some(&snap(Done, r)), &snap(Running, Some("r2")), &c), vec![start()]);
}

#[test]
fn snoozed_raises_only_questions() {
    let c = Ctx { snoozed: true, ..ctx() };
    let r = Some("r");
    assert_eq!(on_change(Some(&snap(Done, r)), &snap(Running, Some("r2")), &c), vec![]);
    assert_eq!(on_change(Some(&snap(Running, r)), &snap(Done, r), &c), vec![Attention::Clear]);
    assert_eq!(on_change(Some(&snap(Running, r)), &snap(Failed, r), &c), vec![Attention::Clear]);
    assert_eq!(on_change(Some(&snap(Running, r)), &snap(Limited, r), &c), vec![Attention::Clear]);
    assert_eq!(on_change(Some(&snap(Running, r)), &snap(NeedsYou, r), &c), vec![notify(ASK), Attention::Bell]);
}

#[test]
fn unopened_matches_the_board() {
    let t = |s| snap(s, Some("r"));
    let n = |body: &str| vec![Attention::NeedsYou { title: "T3: Fix it".into(), body: body.into() }];
    assert_eq!(unopened(None, &t(NeedsYou), &ctx()), vec![]);
    assert_eq!(unopened(Some(NeedsYou), &t(NeedsYou), &ctx()), vec![]);
    assert_eq!(unopened(Some(Running), &t(NeedsYou), &ctx()), n(ASK));
    assert_eq!(unopened(Some(Done), &t(Limited), &ctx()), n("usage limit reached"));
    assert_eq!(unopened(Some(Waiting), &t(Done), &ctx()), n("reply ready"));
    assert_eq!(unopened(Some(Running), &t(Failed), &ctx()), n("turn failed"));
    assert_eq!(unopened(Some(Idle), &t(Done), &ctx()), vec![]);
    let untitled = Snapshot { title: None, ..t(NeedsYou) };
    assert_eq!(unopened(Some(Idle), &untitled, &ctx()), vec![Attention::NeedsYou { title: "T3: thread".into(), body: ASK.into() }]);
    let snoozed = Ctx { snoozed: true, ..ctx() };
    assert_eq!(unopened(Some(Running), &t(Done), &snoozed), vec![]);
    assert_eq!(unopened(Some(Running), &t(NeedsYou), &snoozed), n(ASK));
}

fn key() -> ThreadKey {
    ThreadKey::new("e", "t").unwrap()
}

#[test]
fn tracker_raises_one_turn_end_per_run() {
    let mut tr = Tracker::new();
    let r = Some("r1");
    assert_eq!(tr.observe(&key(), snap(Running, r), &ctx()), vec![start()]);
    assert_eq!(tr.observe(&key(), snap(Done, r), &ctx()), vec![end(true), notify("reply ready")]);
    // the same run reported failed afterwards: the failure still goes out, as it did before
    assert_eq!(tr.observe(&key(), snap(Failed, r), &ctx()), vec![end(false)]);
    // but nothing more for that turn
    assert_eq!(tr.observe(&key(), snap(Done, Some("r0")), &ctx()), vec![end(true), notify("reply ready")]);
    assert_eq!(tr.observe(&key(), snap(Failed, r), &ctx()), vec![]);
}

#[test]
fn a_turn_resuming_under_the_same_run_ends_again() {
    // done -> waiting -> done on one run: background tasks or a thread wait woke it
    let mut tr = Tracker::new();
    let r = Some("r1");
    assert_eq!(tr.observe(&key(), snap(Running, r), &ctx()), vec![start()]);
    assert_eq!(tr.observe(&key(), snap(Done, r), &ctx()), vec![end(true), notify("reply ready")]);
    assert_eq!(tr.observe(&key(), snap(Waiting, r), &ctx()), vec![start()]);
    assert_eq!(tr.observe(&key(), snap(Done, r), &ctx()), vec![end(true), notify("reply ready")]);
    assert_eq!(tr.observe(&key(), snap(Running, r), &ctx()), vec![start()]);
    assert_eq!(tr.observe(&key(), snap(Failed, r), &ctx()), vec![end(false)]);
}

#[test]
fn restore_never_invents_done() {
    let mut tr = Tracker::new();
    tr.observe(&key(), snap(Running, Some("r1")), &ctx());
    let b: Baseline = serde_json::from_str(&serde_json::to_string(&tr.baseline()).unwrap()).unwrap();
    // the turn that was running at the restart ends: no done, the notification still comes
    let mut tr = Tracker::restore(b.clone());
    assert_eq!(tr.observe(&key(), snap(Running, Some("r1")), &ctx()), vec![]);
    assert_eq!(tr.observe(&key(), snap(Done, Some("r1")), &ctx()), vec![notify("reply ready")]);
    // a whole turn ran while down
    let mut tr = Tracker::restore(b.clone());
    assert_eq!(tr.observe(&key(), snap(Done, Some("r2")), &ctx()), vec![notify("reply ready")]);
    // failures and questions do come through
    let mut tr = Tracker::restore(b.clone());
    assert_eq!(tr.observe(&key(), snap(Failed, Some("r1")), &ctx()), vec![end(false)]);
    let mut tr = Tracker::restore(b);
    assert_eq!(tr.observe(&key(), snap(NeedsYou, Some("r1")), &ctx()), vec![notify(ASK), Attention::Bell]);
    // a turn that starts after the restart ends normally
    assert_eq!(tr.observe(&key(), snap(Running, Some("r2")), &ctx()), vec![start()]);
    assert_eq!(tr.observe(&key(), snap(Done, Some("r2")), &ctx()), vec![end(true), notify("reply ready")]);
}

#[test]
fn baseline_prunes_old_threads() {
    let mut tr = Tracker::new();
    tr.observe(&key(), snap(Done, None), &ctx());
    let mut b = tr.baseline();
    b.prune(now() + chrono::Duration::seconds(1));
    assert!(b.threads.is_empty());
}

fn arb_state() -> impl Strategy<Value = State> {
    prop::sample::select(State::ALL.to_vec())
}

fn arb_snap() -> impl Strategy<Value = Snapshot> {
    (arb_state(), prop::option::of(0u8..4)).prop_map(|(s, r)| Snapshot { state: s, run_id: r.map(|r| format!("r{r}")), title: None })
}

proptest! {
    #[test]
    fn no_notifications_while_seen(prev in prop::option::of(arb_snap()), new in arb_snap(), snoozed: bool) {
        let c = Ctx { seen: true, snoozed, ..ctx() };
        for a in on_change(prev.as_ref(), &new, &c) {
            prop_assert!(!matches!(a, Attention::NeedsYou { .. } | Attention::Bell), "{a:?}");
        }
        prop_assert!(unopened(prev.map(|p| p.state), &new, &c).is_empty());
    }

    #[test]
    fn snoozed_only_asks(prev in prop::option::of(arb_snap()), new in arb_snap()) {
        let c = Ctx { snoozed: true, ..ctx() };
        for a in on_change(prev.as_ref(), &new, &c) {
            match a {
                Attention::NeedsYou { .. } | Attention::Bell => prop_assert_eq!(new.state, NeedsYou),
                Attention::TurnStart { .. } | Attention::TurnEnd { .. } => prop_assert!(false, "{:?}", a),
                Attention::Clear => {}
            }
        }
    }

    #[test]
    fn one_turn_end_per_started_turn(seq in prop::collection::vec((arb_snap(), any::<bool>(), any::<bool>()), 0..40), restore: bool) {
        // per run: the turn ends raised since its latest turn start
        let mut ends: std::collections::HashMap<String, Vec<bool>> = Default::default();
        let mut tr = Tracker::new();
        for (i, (s, seen, snoozed)) in seq.into_iter().enumerate() {
            if restore && i == 5 {
                tr = Tracker::restore(tr.baseline());
            }
            let Some(run) = s.run_id.clone() else {
                tr.observe(&key(), s, &Ctx { seen, snoozed, ..ctx() });
                continue;
            };
            let c = Ctx { seen, snoozed, ..ctx() };
            for a in tr.observe(&key(), s, &c) {
                match a {
                    Attention::TurnStart { .. } => drop(ends.insert(run.clone(), vec![])),
                    Attention::TurnEnd { ok } => {
                        let e = ends.entry(run.clone()).or_default();
                        e.push(ok);
                        // one end per started turn, or an ok end followed by a failure
                        prop_assert!(e.len() == 1 || *e == [true, false], "{}: {:?}", run, e);
                    }
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn restore_never_raises_done_for_unseen_starts(prev in arb_snap(), next in prop::collection::vec(arb_snap(), 1..6)) {
        let mut tr = Tracker::new();
        tr.observe(&key(), prev.clone(), &ctx());
        let mut tr = Tracker::restore(tr.baseline());
        let busy_run = matches!(prev.state, Running | Waiting).then_some(prev.run_id).flatten();
        for (i, s) in next.into_iter().enumerate() {
            let run = s.run_id.clone();
            let out = tr.observe(&key(), s, &ctx());
            if out.iter().any(|a| matches!(a, Attention::TurnStart { .. })) {
                break;
            }
            // the first look after the restart, and the run that was going at the restart
            if i == 0 || (run.is_some() && run == busy_run) {
                prop_assert!(!out.contains(&Attention::TurnEnd { ok: true }), "{:?}", out);
            }
        }
    }
}

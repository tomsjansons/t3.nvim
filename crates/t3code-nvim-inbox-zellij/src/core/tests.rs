use super::*;
use crate::events::PaneInfo;
use proptest::prelude::*;

const HOME: u32 = 1;
const MAIN: u32 = 0;
const INBOX_TAB: u32 = 1;

fn key(t: &str) -> ThreadKey {
    ThreadKey::new("e", t).unwrap()
}

fn entry(t: &str, state: State) -> InboxEntry {
    InboxEntry { title: format!("title {t}"), state, machine: None, tag: key(t).tag() }
}

fn ctx(panes: &[(&str, &[u32])]) -> InboxContext {
    InboxContext {
        session: Some("s".into()),
        main_pane: Some(MAIN),
        home_pane: Some(HOME),
        viewers: [MAIN].into(),
        panes: panes.iter().map(|(k, p)| (key(k), p.to_vec())).collect(),
    }
}

fn initial() -> ZEvent {
    ZEvent::Initial {
        panes: vec![
            PaneInfo { id: MAIN, tab: 0, title: "nvim".into(), ..Default::default() },
            PaneInfo { id: HOME, tab: INBOX_TAB, title: "T3 inbox".into(), ..Default::default() },
        ],
        clients: vec![(1, Some(0), Some(MAIN))],
    }
}

/// A core in session `s`, synced, with no entries.
fn ready() -> Core {
    let mut c = Core::new(Config::default());
    let out = c.handle(0, Input::Context(ctx(&[])));
    assert_eq!(out, [Action::Session(Some("s".into()))]);
    let out = c.handle(0, Input::Event(initial()));
    assert_eq!(out, [Action::ListPanes, Action::Emit(InboxEvent::Visibility { pane_id: MAIN, active: true })]);
    // the home pane doesn't ignore its output yet: it is told to, once
    assert_eq!(c.handle(0, Input::Panes(Some(listed(&[])))), [Action::IgnoreOutput(HOME)]);
    assert!(c.handle(0, Input::Panes(Some(listed(&[])))).is_empty(), "not toggled back");
    c
}

/// `list-panes`: main and home (not ignoring output), plus notifier panes `(id, status)`.
fn listed(extra: &[(u32, &str)]) -> Vec<PaneInfo> {
    let mut v = vec![
        PaneInfo { id: MAIN, tab: 0, title: "nvim".into(), status: "Idle".into(), ignore_output: Some(false) },
        PaneInfo {
            id: HOME,
            tab: INBOX_TAB,
            title: "T3 inbox".into(),
            status: "NewOutput".into(),
            ignore_output: Some(false),
        },
    ];
    for (id, st) in extra {
        v.push(PaneInfo {
            id: *id,
            tab: INBOX_TAB,
            title: format!("x [0000000{id}]"),
            status: st.to_string(),
            ignore_output: Some(false),
        });
    }
    v
}

/// Track `t` and answer its `zellij run` with `pane`.
fn tracked(c: &mut Core, now: Ms, t: &str, pane: u32) {
    let out = c.handle(now, Input::Track(key(t), entry(t, State::Running)));
    assert!(matches!(&out[..], [Action::Spawn { key: k, tab: INBOX_TAB, .. }] if *k == key(t)), "{out:?}");
    let out = c.handle(now, Input::Spawned(key(t), Some(pane)));
    assert_eq!(out, [Action::IgnoreOutput(pane)], "a new pane ignores its output");
}

fn focus(pane: u32, tab: u32) -> Input {
    Input::Event(ZEvent::PaneFocused { client: 1, pane: Some(pane), tab: Some(tab) })
}

#[test]
fn a_tracked_thread_gets_a_named_pane() {
    let mut c = ready();
    let out = c.handle(5, Input::Track(key("t1"), entry("t1", State::Running)));
    assert_eq!(
        out,
        [Action::Spawn { key: key("t1"), tab: INBOX_TAB, name: format!("● title t1 [{}]", key("t1").tag()) }]
    );
    assert_eq!(c.handle(6, Input::Spawned(key("t1"), Some(7))), [Action::IgnoreOutput(7)], "already named so");
    assert_eq!(c.key_of(7), Some(&key("t1")));
    // its state changes: the pane is renamed, once
    let out = c.handle(7, Input::Update(key("t1"), entry("t1", State::NeedsYou)));
    assert_eq!(out, [Action::Rename { pane: 7, name: format!("◆ title t1 [{}]", key("t1").tag()) }]);
    assert!(c.handle(8, Input::Update(key("t1"), entry("t1", State::NeedsYou))).is_empty());
}

#[test]
fn panes_wait_for_the_inbox_tab() {
    let mut c = Core::new(Config::default());
    assert!(c.handle(0, Input::Track(key("t1"), entry("t1", State::Running))).is_empty(), "no session yet");
    assert_eq!(c.handle(0, Input::Context(ctx(&[]))), [Action::Session(Some("s".into()))], "no tab known yet");
    let out = c.handle(0, Input::Event(initial()));
    assert!(out.iter().any(|a| matches!(a, Action::Spawn { tab: INBOX_TAB, .. })), "{out:?}");
}

#[test]
fn a_jump_is_debounced_then_bounces() {
    let mut c = ready();
    tracked(&mut c, 0, "t1", 7);
    tracked(&mut c, 0, "t2", 8);
    // go-to-next-attention: the tab switch, the tab's previously focused pane, then the target
    assert!(c
        .handle(1000, Input::Event(ZEvent::TabFocused { client: 1, tab: INBOX_TAB }))
        .iter()
        .all(|a| matches!(a, Action::Emit(InboxEvent::Visibility { .. }))));
    assert!(c.handle(1001, focus(7, INBOX_TAB)).is_empty());
    assert!(c.handle(1030, focus(8, INBOX_TAB)).is_empty());
    assert_eq!(c.next_wake(), Some(1121), "120 ms after the first");
    assert!(c.handle(1100, Input::Tick).is_empty(), "still gathering");
    let out = c.handle(1121, Input::Tick);
    assert_eq!(out, [Action::Emit(InboxEvent::Activated(key("t2"))), Action::Focus(HOME), Action::Focus(MAIN)]);
    // the bounce's own focus events activate nothing
    c.handle(1130, focus(HOME, INBOX_TAB));
    c.handle(1131, Input::Event(ZEvent::TabFocused { client: 1, tab: 0 }));
    c.handle(1132, focus(MAIN, 0));
    let out = c.handle(1300, Input::Tick);
    assert!(!out.iter().any(|a| matches!(a, Action::Emit(InboxEvent::Activated(_)) | Action::Focus(_))), "{out:?}");
}

#[test]
fn opening_the_inbox_tab_by_hand_is_no_jump() {
    let mut c = ready();
    tracked(&mut c, 0, "t1", 7);
    tracked(&mut c, 0, "t2", 8);
    // the tab's focus sits on the newest notifier (run --stacked moved it there); a click on
    // the tab focuses it, once
    c.handle(1000, Input::Event(ZEvent::TabFocused { client: 1, tab: INBOX_TAB }));
    c.handle(1001, focus(8, INBOX_TAB));
    let out = c.handle(1200, Input::Tick);
    assert!(!out.iter().any(|a| matches!(a, Action::Emit(InboxEvent::Activated(_)) | Action::Focus(_))), "{out:?}");
    // a jump to an entry that asks may focus it only once: that is a jump
    c.handle(2000, Input::Signal(key("t2"), Attention::NeedsYou { title: "x".into(), body: "y".into() }));
    c.handle(2001, focus(8, INBOX_TAB));
    let out = c.handle(2200, Input::Tick);
    assert_eq!(out, [Action::Emit(InboxEvent::Activated(key("t2"))), Action::Focus(HOME), Action::Focus(MAIN)]);
}

#[test]
fn a_tab_switch_hides_the_main_pane() {
    let mut c = ready();
    let out = c.handle(1, Input::Event(ZEvent::TabFocused { client: 1, tab: INBOX_TAB }));
    assert_eq!(out, [Action::Emit(InboxEvent::Visibility { pane_id: MAIN, active: false })]);
    // a second client shows the T3 tab
    c.handle(2, Input::Event(ZEvent::ClientAttached { client: 2 }));
    let out = c.handle(2, Input::Event(ZEvent::TabFocused { client: 2, tab: 0 }));
    assert_eq!(out, [Action::Emit(InboxEvent::Visibility { pane_id: MAIN, active: true })]);
    // everyone detaches: nothing is on screen
    c.handle(3, Input::Event(ZEvent::ClientDetached { client: 2 }));
    let out = c.handle(3, Input::Event(ZEvent::ClientDetached { client: 1 }));
    assert!(out.is_empty(), "client 1 was already on the inbox tab");
    let out = c.handle(4, Input::Event(ZEvent::ClientAttached { client: 3 }));
    assert!(out.is_empty());
    let out = c.handle(4, Input::Event(ZEvent::TabFocused { client: 3, tab: 0 }));
    assert_eq!(out, [Action::Emit(InboxEvent::Visibility { pane_id: MAIN, active: true })]);
}

#[test]
fn seen_and_clear_mark_the_pane_seen() {
    let mut c = ready();
    tracked(&mut c, 0, "t1", 7);
    assert_eq!(c.handle(1, Input::Seen(key("t1"))), [Action::MarkSeen(7)]);
    assert_eq!(c.handle(2, Input::Signal(key("t1"), Attention::Clear)), [Action::MarkSeen(7)]);
    assert!(
        c.handle(3, Input::Signal(key("t1"), Attention::TurnEnd { ok: true })).is_empty(),
        "escapes go through the pane client"
    );
    assert!(c.handle(3, Input::Seen(key("nope"))).is_empty());
}

#[test]
fn retire_closes_and_the_close_event_is_ours() {
    let mut c = ready();
    tracked(&mut c, 0, "t1", 7);
    assert_eq!(c.handle(1, Input::Retire(key("t1"))), [Action::Close(7)]);
    assert!(
        c.handle(2, Input::Event(ZEvent::PaneClosed { pane: Some(7) })).is_empty(),
        "no PaneGone for our own close"
    );
    assert!(c.slots().is_empty());
}

#[test]
fn the_user_closing_a_pane_untracks_it() {
    let mut c = ready();
    tracked(&mut c, 0, "t1", 7);
    let out = c.handle(1, Input::Event(ZEvent::PaneClosed { pane: Some(7) }));
    assert_eq!(out, [Action::Emit(InboxEvent::PaneGone(key("t1")))]);
    // and a new turn makes a new pane
    tracked(&mut c, 2, "t1", 9);
}

#[test]
fn retired_while_spawning_is_closed_when_made() {
    let mut c = ready();
    c.handle(0, Input::Track(key("t1"), entry("t1", State::Running)));
    assert!(c.handle(1, Input::Retire(key("t1"))).is_empty());
    assert_eq!(c.handle(2, Input::Spawned(key("t1"), Some(7))), [Action::Close(7)]);
    assert!(c.slots().is_empty());
}

#[test]
fn a_failed_run_untracks() {
    let mut c = ready();
    c.handle(0, Input::Track(key("t1"), entry("t1", State::Running)));
    assert_eq!(c.handle(1, Input::Spawned(key("t1"), None)), [Action::Emit(InboxEvent::PaneGone(key("t1")))]);
}

#[test]
fn hellos_adopt_panes_and_close_duplicates() {
    let mut c = ready();
    // after a restart: t1's old pane says hello (no track), the hub sends its entry later
    assert_eq!(c.handle(0, Input::Context(ctx(&[("t1", &[5])]))), [Action::ListPanes]);
    assert_eq!(c.key_of(5), Some(&key("t1")));
    // it still shows a failure, and doesn't ignore output yet
    assert_eq!(c.handle(0, Input::Panes(Some(listed(&[(5, "Failed")])))), [Action::IgnoreOutput(5)]);
    assert!(c.slots()[&key("t1")].alert, "its attention, as Zellij shows it");
    assert_eq!(
        c.handle(1, Input::Update(key("t1"), entry("t1", State::Done))),
        [Action::Rename { pane: 5, name: format!("✓ title t1 [{}]", key("t1").tag()) }]
    );
    // a second pane for it: closed
    assert_eq!(c.handle(2, Input::Context(ctx(&[("t1", &[5, 6])]))), [Action::Close(6)]);
    // a pane made while the old one reconnected: the old one wins
    c.handle(3, Input::Track(key("t2"), entry("t2", State::Running)));
    let out = c.handle(4, Input::Context(ctx(&[("t1", &[5]), ("t2", &[8])])));
    assert!(out.iter().any(|a| matches!(a, Action::Rename { pane: 8, .. })), "{out:?}");
    assert_eq!(c.handle(5, Input::Spawned(key("t2"), Some(9))), [Action::Close(9)]);
    assert_eq!(c.key_of(8), Some(&key("t2")));
}

#[test]
fn the_cap_retires_the_one_seen_longest_ago() {
    let mut c = Core::new(Config { cap: 3, ..Config::default() });
    c.handle(0, Input::Context(ctx(&[])));
    c.handle(0, Input::Event(initial()));
    tracked(&mut c, 0, "a", 10);
    tracked(&mut c, 1, "b", 11);
    tracked(&mut c, 2, "c", 12);
    c.handle(3, Input::Signal(key("a"), Attention::NeedsYou { title: "x".into(), body: "y".into() }));
    c.handle(4, Input::Seen(key("c")));
    c.handle(5, Input::Seen(key("b")));
    // a and its question stay; c was seen before b
    let out = c.handle(6, Input::Track(key("d"), entry("d", State::Running)));
    assert_eq!(out[..2], [Action::Close(12), Action::Emit(InboxEvent::PaneGone(key("c")))]);
    assert!(matches!(&out[2], Action::Spawn { key: k, .. } if *k == key("d")));
}

#[test]
fn seen_quiet_entries_retire_after_a_while() {
    let mut c = Core::new(Config { idle_retire: 1000, ..Config::default() });
    c.handle(0, Input::Context(ctx(&[])));
    c.handle(0, Input::Event(initial()));
    tracked(&mut c, 0, "t1", 7);
    tracked(&mut c, 0, "t2", 8);
    c.handle(0, Input::Update(key("t1"), entry("t1", State::Done)));
    c.handle(10, Input::Seen(key("t1")));
    c.handle(10, Input::Seen(key("t2"))); // still running: stays
    assert_eq!(c.next_wake(), Some(1010).min(Some(10_000)));
    let out = c.handle(1010, Input::Tick);
    assert_eq!(out, [Action::Close(7), Action::Emit(InboxEvent::PaneGone(key("t1")))]);
    assert_eq!(c.slots().len(), 1);
}

#[test]
fn orphans_are_closed_once_at_startup() {
    let mut c = ready();
    tracked(&mut c, 0, "t1", 7);
    assert_eq!(c.next_wake(), Some(25_000), "after the hub's re-adoption grace");
    assert!(Config::default().orphan_grace > READOPT_GRACE_SECS as Ms * 1000);
    assert_eq!(c.handle(25_000, Input::Tick), [Action::ListPanes]);
    let panes = vec![
        PaneInfo { id: HOME, tab: INBOX_TAB, title: "T3 inbox".into(), ..Default::default() },
        PaneInfo { id: 7, tab: INBOX_TAB, title: format!("● x [{}]", key("t1").tag()), ..Default::default() },
        PaneInfo { id: 20, tab: INBOX_TAB, title: "✓ old [0badc0de]".into(), ..Default::default() },
        PaneInfo { id: 21, tab: INBOX_TAB, title: "a shell".into(), ..Default::default() },
        PaneInfo { id: 22, tab: 0, title: "elsewhere [0badc0df]".into(), ..Default::default() },
    ];
    assert_eq!(c.handle(25_001, Input::Panes(Some(panes))), [Action::Close(20)]);
    assert_eq!(c.next_wake(), None);
    // a later session change doesn't check again
    c.handle(20_000, Input::Context(InboxContext::default()));
    c.handle(20_000, Input::Context(ctx(&[])));
    assert!(!c.handle(40_000, Input::Tick).contains(&Action::ListPanes));
}

#[test]
fn another_session_starts_over() {
    let mut c = ready();
    tracked(&mut c, 0, "t1", 7);
    // the session's clients went (a blip): nothing forgotten
    assert_eq!(c.handle(1, Input::Context(InboxContext::default())), [Action::Session(None)]);
    assert_eq!(c.handle(2, Input::Context(ctx(&[("t1", &[7])]))), [Action::Session(Some("s".into()))]);
    assert_eq!(c.key_of(7), Some(&key("t1")));
    // a different one: the old entries are gone
    let other = InboxContext { session: Some("s2".into()), ..ctx(&[]) };
    let out = c.handle(3, Input::Context(other));
    assert_eq!(out, [Action::Emit(InboxEvent::PaneGone(key("t1"))), Action::Session(Some("s2".into()))]);
    assert!(c.slots().is_empty());
}

// ── properties ──────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
enum Step {
    Track(u8),
    Update(u8, u8),
    Seen(u8),
    Retire(u8),
    Spawned(u8, Option<u32>),
    Focus(u32),
    Tab(u32),
    Closed(u32),
    Hello(u8, u32),
    Wait(u16),
}

fn step() -> impl Strategy<Value = Step> {
    let k = 0u8..6;
    let p = 0u32..30;
    prop_oneof![
        k.clone().prop_map(Step::Track),
        (k.clone(), 0u8..8).prop_map(|(k, s)| Step::Update(k, s)),
        k.clone().prop_map(Step::Seen),
        k.clone().prop_map(Step::Retire),
        (k.clone(), prop::option::of(p.clone())).prop_map(|(k, p)| Step::Spawned(k, p)),
        p.clone().prop_map(Step::Focus),
        (0u32..3).prop_map(Step::Tab),
        p.clone().prop_map(Step::Closed),
        (k, p).prop_map(|(k, p)| Step::Hello(k, p)),
        (0u16..2000).prop_map(Step::Wait),
    ]
}

proptest! {
    /// Whatever happens: a pane belongs to at most one thread, the cap holds for new panes, a jump always
    /// bounces home then to Neovim, and nothing but a notifier pane is ever closed or renamed.
    #[test]
    fn invariants(steps in prop::collection::vec(step(), 1..120)) {
        let mut c = Core::new(Config { cap: 4, debounce: 120, idle_retire: 5000, orphan_grace: 3000 });
        let mut now = 0;
        c.handle(now, Input::Context(ctx(&[])));
        c.handle(now, Input::Event(initial()));
        let mut hellos: BTreeMap<ThreadKey, Vec<u32>> = BTreeMap::new();
        for s in steps {
            let input = match s {
                Step::Track(k) => Input::Track(key(&k.to_string()), entry(&k.to_string(), State::Running)),
                Step::Update(k, st) => Input::Update(key(&k.to_string()), entry(&k.to_string(), State::ALL[st as usize % State::ALL.len()])),
                Step::Seen(k) => Input::Seen(key(&k.to_string())),
                Step::Retire(k) => Input::Retire(key(&k.to_string())),
                Step::Spawned(k, p) => Input::Spawned(key(&k.to_string()), p.map(|p| p + 100)),
                Step::Focus(p) => focus(p + 100, INBOX_TAB),
                Step::Tab(t) => Input::Event(ZEvent::TabFocused { client: 1, tab: t }),
                Step::Closed(p) => Input::Event(ZEvent::PaneClosed { pane: Some(p + 100) }),
                Step::Hello(k, p) => {
                    let v = hellos.entry(key(&k.to_string())).or_default();
                    if !v.contains(&(p + 100)) { v.push(p + 100); }
                    let mut cx = ctx(&[]);
                    cx.panes = hellos.clone();
                    Input::Context(cx)
                }
                Step::Wait(ms) => { now += ms as u64; Input::Tick }
            };
            let out = c.handle(now, input);
            for (i, a) in out.iter().enumerate() {
                match a {
                    Action::Close(p) | Action::Rename { pane: p, .. } | Action::MarkSeen(p) => prop_assert!(*p >= 100, "{a:?}"),
                    Action::Emit(InboxEvent::Activated(_)) => {
                        prop_assert_eq!(&out[i + 1..i + 3], &[Action::Focus(HOME), Action::Focus(MAIN)]);
                    }
                    _ => {}
                }
            }
            let mut panes = BTreeSet::new();
            for s in c.slots().values() {
                if let Some(p) = s.pane { prop_assert!(panes.insert(p), "pane {p} twice"); }
            }
            // re-adopted panes may exceed the cap; a new one is only made below it
            let live = c.slots().values().filter(|s| s.pane.is_some() || s.spawning).count();
            if out.iter().any(|a| matches!(a, Action::Spawn { .. })) {
                prop_assert!(live <= 4, "{live} panes");
            }
        }
    }
}

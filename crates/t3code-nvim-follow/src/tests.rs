use super::check::Checked;
use super::*;
use proptest::prelude::*;
use serde_json::json;

fn env(local: bool) -> Env {
    Env { id: "e1".into(), label: "box".into(), local }
}

fn follower(history: i64) -> Follower {
    Follower::new(Config { env: env(true), history })
}

fn now() -> DateTime<Utc> {
    "2026-11-29T12:00:00Z".parse().unwrap()
}

fn page(items: Value, thread: Value, more: bool) -> Obj {
    obj(json!({"items": items, "thread": thread, "hasMore": more}))
}

fn probe(count: i64) -> Obj {
    obj(json!({"thread": {"itemCount": count}}))
}

fn item(id: &str, pos: i64, typ: &str, status: &str) -> Value {
    json!({"itemId": id, "position": pos, "type": typ, "status": status, "text": format!("{id} text")})
}

fn feed(f: &mut Follower, res: Result<&Obj, ReadError>) -> Step {
    let req = f.next_read();
    f.on_read(req, res, now())
}

fn pl(r: ReadRequest) -> (i64, i64) {
    (r.after_position, r.limit)
}

fn read_of(s: &Step) -> Option<(i64, i64)> {
    match s.next {
        Next::Read(r) => Some(pl(r)),
        _ => None,
    }
}

fn items_of(events: &[ThreadEvent]) -> Vec<(String, Phase)> {
    events
        .iter()
        .filter_map(|e| match e {
            ThreadEvent::Item { item, phase } => Some((item.st("itemId").to_string(), *phase)),
            _ => None,
        })
        .collect()
}

#[test]
fn initial_poll_probes_then_reads_history() {
    let mut f = follower(10);
    assert_eq!(pl(f.start_poll()), (0, 1));
    let s = feed(&mut f, Ok(&probe(50)));
    assert_eq!(read_of(&s), Some((39, 100)));
    // short threads read from the very first item
    let mut f = follower(10);
    f.start_poll();
    let s = feed(&mut f, Ok(&probe(3)));
    assert_eq!(read_of(&s), Some((-1, 100)));
}

#[test]
fn older_servers_fall_back_from_minus_one_to_zero() {
    let mut f = follower(10);
    f.start_poll();
    feed(&mut f, Ok(&probe(3)));
    let s = feed(&mut f, Err(ReadError::Rejected));
    assert_eq!(read_of(&s), Some((0, 100)));
    assert_eq!(feed(&mut f, Err(ReadError::Rejected)).next, Next::Failed);
    // a failed probe fails the poll
    let mut f = follower(10);
    f.start_poll();
    assert_eq!(feed(&mut f, Err(ReadError::Rejected)).next, Next::Failed);
}

#[test]
fn a_server_that_took_minus_one_is_not_treated_as_old() {
    let mut f = follower(10);
    f.start_poll();
    feed(&mut f, Ok(&probe(0)));
    feed(&mut f, Ok(&page(json!([item("a", 0, "command", "running")]), json!({}), false)));
    assert_eq!(f.start_poll().after_position, -1);
    assert_eq!(
        feed(&mut f, Err(ReadError::Rejected)).next,
        Next::Failed,
        "it took -1 before: a hiccup, not an old server"
    );
    assert!(!f.fell_back());
    assert_eq!(f.start_poll().after_position, -1);
}

#[test]
fn transient_errors_never_fall_back() {
    let mut f = follower(10);
    f.start_poll();
    feed(&mut f, Ok(&probe(3)));
    assert_eq!(feed(&mut f, Err(ReadError::Transient)).next, Next::Failed);
    assert!(!f.fell_back());
    assert_eq!(pl(f.start_poll()), (-1, 100));
}

#[test]
fn stale_results_are_ignored() {
    let mut f = follower(10);
    let old = f.start_poll();
    feed(&mut f, Ok(&probe(1)));
    let stale_page = f.next_read();
    // a /redraw while that page was in flight
    f.reset();
    let probe_req = f.start_poll();
    let d = page(json!([item("a", 0, "x", "completed")]), json!({"status": "completed"}), false);
    let s = f.on_read(stale_page, Ok(&d), now());
    assert_eq!(s, Step { events: vec![], next: Next::Stale });
    assert_eq!(f.on_read(old, Ok(&probe(1)), now()).next, Next::Stale);
    // the current request still goes through
    assert_eq!(read_of(&f.on_read(probe_req, Ok(&probe(1)), now())), Some((-1, 100)));
    // and a result can't be fed twice
    assert_eq!(f.on_read(probe_req, Ok(&probe(1)), now()).next, Next::Stale);
}

#[test]
fn header_items_transition_state_in_order() {
    let mut f = follower(10);
    f.start_poll();
    feed(&mut f, Ok(&probe(2)));
    let d = page(
        json!([item("a", 0, "user_message", "completed"), item("b", 1, "assistant_message", "completed")]),
        json!({"threadId": "t1", "title": "Hello", "status": "completed", "latestRunId": "r1", "model": "m", "settled": true}),
        false,
    );
    let s = feed(&mut f, Ok(&d));
    assert_eq!(s.next, Next::Done);
    assert!(
        matches!(&s.events[0], ThreadEvent::Header(m) if m.title.as_deref() == Some("Hello") && m.model.as_deref() == Some("m"))
    );
    assert_eq!(items_of(&s.events), vec![("a".into(), Phase::Final), ("b".into(), Phase::Final)]);
    assert!(matches!(&s.events[3], ThreadEvent::Transition { old: None, new: State::Settled, initial: true, .. }));
    assert!(matches!(&s.events[4], ThreadEvent::State { state: State::Settled, .. }));
    assert_eq!(s.events[5], ThreadEvent::Settled);
    assert_eq!(f.cursor(), 1);
    // the next poll emits nothing new, but says settled again
    assert_eq!(pl(f.start_poll()), (1, 100));
    let s = feed(
        &mut f,
        Ok(&page(
            json!([]),
            json!({"threadId": "t1", "title": "Hello", "status": "completed", "settled": true, "latestRunId": "r1"}),
            false,
        )),
    );
    assert_eq!(s.events, vec![ThreadEvent::Settled]);
}

#[test]
fn open_items_are_reread_and_asks_shown_early() {
    let mut f = follower(10);
    f.start_poll();
    feed(&mut f, Ok(&probe(0)));
    let running = json!({"title": "T", "status": "running", "latestRunId": "r1"});
    let d = page(
        json!([
            item("a", 0, "assistant_message", "completed"),
            item("q", 1, "user_input_request", "pending"),
            item("c", 2, "command", "running")
        ]),
        running.clone(),
        false,
    );
    let s = feed(&mut f, Ok(&d));
    assert_eq!(items_of(&s.events), vec![("a".into(), Phase::Final), ("q".into(), Phase::Ask)]);
    assert_eq!(f.cursor(), 0, "re-read from the first open item");
    assert!(s
        .events
        .iter()
        .any(|e| matches!(e, ThreadEvent::State { state: State::Running, detail, .. } if detail == "c text")));
    assert_eq!(f.interval(now()), Duration::from_secs(1));
    // the question gets answered, the command finishes
    assert_eq!(f.start_poll().after_position, 0);
    let d = page(
        json!([item("q", 1, "user_input_request", "completed"), item("c", 2, "command", "completed")]),
        running,
        false,
    );
    let s = feed(&mut f, Ok(&d));
    assert_eq!(items_of(&s.events), vec![("q".into(), Phase::AnsweredAsk), ("c".into(), Phase::Final)]);
    assert_eq!(f.cursor(), 2);
}

#[test]
fn a_new_run_with_the_same_state_is_a_transition() {
    let mut f = follower(10);
    f.start_poll();
    feed(&mut f, Ok(&probe(0)));
    feed(&mut f, Ok(&page(json!([]), json!({"status": "completed", "latestRunId": "r1"}), false)));
    f.start_poll();
    let s = feed(&mut f, Ok(&page(json!([]), json!({"status": "completed", "latestRunId": "r2"}), false)));
    let t = s.events.iter().find(|e| matches!(e, ThreadEvent::Transition { .. })).unwrap();
    // reported raw; t3code_nvim_signals reads it as a short turn
    assert!(matches!(t, ThreadEvent::Transition { old: Some(State::Done), new: State::Done, initial: false, .. }));
}

#[test]
fn paging_continues_after_open_items_without_looping() {
    // the old watcher re-read the same full page forever when it started with an open item
    let mut f = follower(10);
    f.start_poll();
    feed(&mut f, Ok(&probe(0)));
    let s = feed(
        &mut f,
        Ok(&page(json!([item("a", 0, "command", "running"), item("b", 1, "x", "completed")]), json!({}), true)),
    );
    assert_eq!(read_of(&s), Some((1, 100)));
    let s = feed(&mut f, Ok(&page(json!([item("c", 2, "x", "completed")]), json!({}), false)));
    assert_eq!(s.next, Next::Done);
    assert_eq!(f.cursor(), -1, "the next poll starts before the open item");
}

#[test]
fn interval_and_bump() {
    let mut f = Follower::new(Config { env: env(false), history: 0 });
    assert_eq!(f.interval(now()), Duration::from_secs(9));
    f.bump(now());
    assert_eq!(f.interval(now() + chrono::Duration::seconds(59)), Duration::from_secs(3));
    assert_eq!(f.interval(now() + chrono::Duration::seconds(61)), Duration::from_secs(9));
}

#[test]
fn reset_shows_everything_again_without_a_transition() {
    let mut f = follower(10);
    f.start_poll();
    feed(&mut f, Ok(&probe(1)));
    let d = page(json!([item("a", 0, "x", "completed")]), json!({"status": "completed", "latestRunId": "r1"}), false);
    feed(&mut f, Ok(&d));
    f.reset();
    assert_eq!(pl(f.start_poll()), (0, 1));
    feed(&mut f, Ok(&probe(1)));
    let s = feed(&mut f, Ok(&d));
    assert!(matches!(s.events[0], ThreadEvent::Header(_)));
    assert_eq!(items_of(&s.events), vec![("a".into(), Phase::Final)]);
    assert!(!s.events.iter().any(|e| matches!(e, ThreadEvent::Transition { .. })));
}

// ── a simulated server ───────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Sim {
    /// Per item: (type index, read number from which it is final, read number it appears at).
    items: Vec<(u8, u8, u8)>,
    /// The server's own page cap.
    cap: usize,
    /// Rejects afterPosition -1 (older servers).
    old: bool,
    /// Per read: extra earlier items to repeat (overlap), and whether the read fails.
    noise: Vec<(u8, bool)>,
    history: i64,
}

const TYPES: [&str; 3] = ["assistant_message", "user_input_request", "command"];

impl Sim {
    fn read(&self, k: usize, req: ReadRequest) -> Result<Obj, ReadError> {
        let (overlap, fail) = self.noise.get(k).copied().unwrap_or((0, false));
        if self.old && req.after_position < 0 {
            return Err(ReadError::Rejected);
        }
        if fail {
            return Err(ReadError::Transient);
        }
        let visible: Vec<usize> = (0..self.items.len()).filter(|&p| self.items[p].2 as usize <= k).collect();
        // positions are dense: only a prefix is visible
        let n = (0..self.items.len()).take_while(|p| visible.contains(p)).count();
        let mk = |p: usize| {
            let (typ, final_at, _) = self.items[p];
            let status = if k >= final_at as usize { "completed" } else { "running" };
            item(&format!("i{p}"), p as i64, TYPES[typ as usize % 3], status)
        };
        if req.limit == 1 && req.after_position == 0 {
            return Ok(obj(json!({"thread": {"itemCount": n}})));
        }
        let start = (req.after_position + 1).max(0) as usize;
        let mut out: Vec<Value> = (start.saturating_sub(overlap as usize)..start.min(n)).map(mk).collect();
        let fresh: Vec<usize> = (start..n).collect();
        let take = fresh.len().min(self.cap);
        out.extend(fresh[..take].iter().map(|&p| mk(p)));
        let more = take < fresh.len();
        Ok(page(Value::Array(out), json!({"status": "running", "latestRunId": "r1"}), more))
    }
}

fn arb_sim() -> impl Strategy<Value = Sim> {
    (
        prop::collection::vec((0u8..3, 0u8..12, 0u8..8), 0..25),
        1usize..6,
        any::<bool>(),
        prop::collection::vec((0u8..4, prop::bool::weighted(0.15)), 0..80),
        0i64..30,
    )
        .prop_map(|(items, cap, old, noise, history)| Sim { items, cap, old, noise, history })
}

proptest! {
    #[test]
    fn follower_never_repeats_or_loses_a_final_item(sim in arb_sim()) {
        let mut c = Checked::new(follower(sim.history));
        let mut k = 0usize;
        let mut first_page_after: Option<i64> = None;
        // poll well past the point where every item is visible and final
        for _ in 0..60 {
            let mut req = c.start_poll();
            for _ in 0..200 {
                let res = sim.read(k, req);
                k += 1;
                if first_page_after.is_none() && req.limit == PAGE && res.is_ok() {
                    first_page_after = Some(req.after_position);
                }
                let step = c.feed(req, res.as_ref().map_err(|e| *e), now());
                prop_assert!(step.is_ok(), "{:?}", step);
                match step.unwrap().next {
                    Next::Read(r) => req = r,
                    Next::Done | Next::Failed | Next::Stale => break,
                }
            }
        }
        // a clean final poll
        let mut quiet = sim.clone();
        quiet.noise.clear();
        let mut req = c.start_poll();
        loop {
            let res = quiet.read(k, req);
            match c.feed(req, res.as_ref().map_err(|e| *e), now()).unwrap().next {
                Next::Read(r) => req = r,
                _ => break,
            }
        }
        let Some(after) = first_page_after else { return Ok(()) };
        // what the initial read covered: `history` back (and, after the old-server fallback to 0,
        // without item 0: a kept quirk)
        let from = if c.f.fell_back() { after.max(0) + 1 } else { after + 1 };
        for p in (from as usize)..sim.items.len() {
            prop_assert!(c.finals.contains(&format!("i{p}")), "item {} lost; after {} finals {:?} sim {:?}", p, after, c.finals, sim);
        }
    }

    #[test]
    fn arbitrary_read_sequences_keep_the_invariants(
        reads in prop::collection::vec(
            prop::option::of((prop::collection::vec((0usize..6, 0i64..12, 0u8..3, any::<bool>()), 0..8), any::<bool>(), 0u8..9)),
            0..40)
    ) {
        let mut c = Checked::new(follower(5));
        let mut req = c.start_poll();
        let states = ["running", "completed", "failed", "idle", "waiting"];
        for r in reads {
            let res = r.map(|(its, more, st)| {
                let items: Vec<Value> = its.iter().map(|&(id, pos, typ, fin)| item(&format!("i{id}"), pos, TYPES[typ as usize], if fin { "completed" } else { "running" })).collect();
                page(Value::Array(items), json!({"status": states[st as usize % 5], "latestRunId": format!("r{}", st % 3), "itemCount": 7}), more)
            });
            let step = c.feed(req, res.as_ref().ok_or(ReadError::Rejected), now());
            prop_assert!(step.is_ok(), "{:?}", step);
            req = match step.unwrap().next {
                Next::Read(r) => r,
                _ => c.start_poll(),
            };
        }
    }
}

//! Random interleavings of inputs: the hub never panics, never writes to a connection that is
//! gone, and per client the `seq` of each key's events only goes up (a `reset` starts over).
mod harness;

use harness::*;
use proptest::prelude::*;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use t3z_hub::{Effect, ErrorInfo, InboxEvent, InputKind};
use t3z_proto::request::Role;
use t3z_proto::{ErrorKind, Event};

#[derive(Clone, Debug)]
enum Step {
    Connect(u64, u8),
    Gone(u64),
    Open { c: u64, k: u8, since: Option<u8>, osc: bool },
    Close { c: u64, k: u8 },
    ListSub { c: u64, all: bool },
    Viewing { c: u64, k: u8, focused: bool },
    Send { c: u64, k: u8, files: bool },
    Settle { c: u64, k: u8 },
    More { c: u64, k: u8 },
    Status(u64),
    Garbage(u64),
    Advance(u8),
    Answer { idx: usize, ok: bool },
    AnswerOp { idx: usize, ok: bool },
    Drain(u64),
    Activate(u8),
    Visible { pane: u8, active: bool },
    Change { k: u8, status: u8 },
}

fn step() -> impl Strategy<Value = Step> {
    let c = 1u64..5;
    let k = 0u8..3;
    prop_oneof![
        (c.clone(), 0u8..5).prop_map(|(c, r)| Step::Connect(c, r)),
        c.clone().prop_map(Step::Gone),
        (c.clone(), k.clone(), proptest::option::of(0u8..30), any::<bool>()).prop_map(|(c, k, since, osc)| Step::Open { c, k, since, osc }),
        (c.clone(), k.clone()).prop_map(|(c, k)| Step::Close { c, k }),
        (c.clone(), any::<bool>()).prop_map(|(c, all)| Step::ListSub { c, all }),
        (c.clone(), k.clone(), any::<bool>()).prop_map(|(c, k, focused)| Step::Viewing { c, k, focused }),
        (c.clone(), k.clone(), any::<bool>()).prop_map(|(c, k, files)| Step::Send { c, k, files }),
        (c.clone(), k.clone()).prop_map(|(c, k)| Step::Settle { c, k }),
        (c.clone(), k.clone()).prop_map(|(c, k)| Step::More { c, k }),
        c.clone().prop_map(Step::Status),
        c.clone().prop_map(Step::Garbage),
        (0u8..40).prop_map(Step::Advance),
        (any::<usize>(), any::<bool>()).prop_map(|(idx, ok)| Step::Answer { idx, ok }),
        (any::<usize>(), any::<bool>()).prop_map(|(idx, ok)| Step::Answer { idx, ok }),
        (any::<usize>(), any::<bool>()).prop_map(|(idx, ok)| Step::AnswerOp { idx, ok }),
        c.clone().prop_map(Step::Drain),
        k.clone().prop_map(Step::Activate),
        (0u8..3, any::<bool>()).prop_map(|(pane, active)| Step::Visible { pane, active }),
        (k, 0u8..5).prop_map(|(k, status)| Step::Change { k, status }),
    ]
}

const ROLES: [Role; 5] = [Role::Main, Role::Aux, Role::Pane, Role::Inbox, Role::Cli];
const STATUSES: [&str; 5] = ["running", "completed", "failed", "waiting", "idle"];

struct World {
    h: H,
    live: HashSet<u64>,
    ever: HashSet<u64>,
    last: HashMap<(u64, String), u64>,
    clock: i64,
}

impl World {
    fn new() -> World {
        let mut h = H::with(|c| {
            c.queue.frames = 12;
            c.osc = Some(Box::new(|a| vec![att(a)]));
        });
        h.t3.threads.insert(
            "L".into(),
            vec![row("t0", "completed", "r1", t0()), row("t1", "running", "r1", t0())],
        );
        for t in ["t0", "t1"] {
            h.t3.items.insert(key("L", t), (0..4).map(|i| item(&format!("{t}{i}"), i, "assistant_message", "x")).collect());
        }
        let eff = h.envs(vec![local(), remote()]);
        let mut w = World { h, live: HashSet::new(), ever: HashSet::new(), last: HashMap::new(), clock: 0 };
        w.check(&eff);
        w
    }

    fn key(k: u8) -> String {
        format!("L:t{k}")
    }

    fn check(&mut self, eff: &[Effect]) {
        for e in eff {
            let (client, frame) = match e {
                Effect::Send { client, frame } => (*client, Some(frame)),
                Effect::Disconnect { client } => (*client, None),
                _ => continue,
            };
            assert!(self.live.contains(&client), "effect for a gone client {client}: {e:?}");
            let Some(frame) = frame else { continue };
            let Ok(Some(ev)) = Event::from_frame(frame) else { continue };
            match &ev {
                Event::Reset(r) => match &r.key {
                    Some(k) => drop(self.last.remove(&(client, k.to_string()))),
                    None => self.last.retain(|(c, _), _| *c != client),
                },
                _ => {
                    if let Some((k, s)) = ev.key_seq() {
                        let slot = self.last.entry((client, k.to_string())).or_insert(0);
                        assert!(s > *slot, "seq for {k} to {client} went from {} to {s}: {ev:?}", *slot);
                        *slot = s;
                    }
                }
            }
        }
    }

    fn run(&mut self, s: Step) {
        let live = |c: &u64| self.live.contains(c);
        let eff = match s {
            Step::Connect(c, r) => {
                if self.ever.contains(&c) {
                    return;
                }
                self.ever.insert(c);
                self.live.insert(c);
                let role = ROLES[r as usize];
                let pane_key = (role == Role::Pane).then(|| key("L", "t1"));
                self.h.connect_with(c, role, pane_key, Some(c as u32 % 3))
            }
            Step::Gone(c) => {
                if !live(&c) {
                    return;
                }
                self.live.remove(&c);
                self.last.retain(|(cl, _), _| *cl != c);
                self.h.gone(c)
            }
            Step::Open { c, k, since, osc } if live(&c) => {
                let mut p = json!({"key": World::key(k), "osc": osc});
                if let Some(s) = since {
                    p["since"] = s.into();
                }
                self.h.req_json(c, "thread.open", p)
            }
            Step::Close { c, k } if live(&c) => self.h.req_json(c, "thread.close", json!({"key": World::key(k)})),
            Step::ListSub { c, all } if live(&c) => self.h.req_json(c, "list.sub", json!({"all": all})),
            Step::Viewing { c, k, focused } if live(&c) => self.h.req_json(c, "viewing", json!({"key": World::key(k), "focused": focused})),
            Step::Send { c, k, files } if live(&c) => {
                let files = if files { json!([{"path": "/tmp/x.png"}]) } else { json!([]) };
                self.h.req_json(c, "send", json!({"key": World::key(k), "text": "hi", "files": files}))
            }
            Step::Settle { c, k } if live(&c) => self.h.req_json(c, "settle", json!({"key": World::key(k)})),
            Step::More { c, k } if live(&c) => self.h.req_json(c, "thread.more", json!({"key": World::key(k), "before": 0})),
            Step::Status(c) if live(&c) => self.h.req_json(c, "status", json!({})),
            Step::Garbage(c) if live(&c) => {
                let frame = t3z_proto::Frame::Request { id: t3z_proto::Id::Num(-1), method: "thread.open".into(), params: Some(json!({"key": 3})) };
                self.h.input(InputKind::ClientFrame { client: c, frame })
            }
            Step::Advance(n) => {
                self.clock += n as i64;
                self.h.advance(n as i64)
            }
            Step::Answer { idx, ok } => {
                if self.h.pending.is_empty() {
                    return;
                }
                let c = self.h.pending.remove(idx % self.h.pending.len());
                let res = match (ok, self.h.t3.answer(&c)) {
                    (true, Some(r)) => r,
                    _ => Err(ErrorInfo::new(ErrorKind::Transport, "flaky")),
                };
                self.h.reply(c.corr, res)
            }
            Step::AnswerOp { idx, ok } => {
                if self.h.ops.is_empty() {
                    return;
                }
                let (corr, _) = self.h.ops.remove(idx % self.h.ops.len());
                let result = if ok { Ok("/cache/remote/x.png".into()) } else { Err(ErrorInfo::new(ErrorKind::Transport, "no")) };
                self.h.input(InputKind::OpsResult { corr, result })
            }
            Step::Drain(c) if live(&c) => self.h.input(InputKind::ClientDrained { client: c, frames: 8, bytes: 4096 }),
            Step::Activate(k) => self.h.input(InputKind::Inbox(InboxEvent::Activated(key("L", &format!("t{k}"))))),
            Step::Visible { pane, active } => self.h.input(InputKind::Inbox(InboxEvent::Visibility { pane_id: pane as u32, active })),
            Step::Change { k, status } => {
                let t = format!("t{k}");
                let rows = self.h.t3.threads.get_mut("L").unwrap();
                let r = row(&t, STATUSES[status as usize], &format!("r{}", self.clock), t0() + chrono::Duration::seconds(self.clock));
                match rows.iter_mut().find(|x| x["threadId"] == t.as_str()) {
                    Some(x) => *x = r,
                    None => rows.push(r),
                }
                return;
            }
            _ => return,
        };
        self.check(&eff);
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 400, ..ProptestConfig::default() })]

    #[test]
    fn random_interleavings_hold_the_invariants(steps in proptest::collection::vec(step(), 1..120)) {
        let mut w = World::new();
        for s in steps {
            w.run(s);
        }
    }
}

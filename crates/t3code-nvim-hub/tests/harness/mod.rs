//! A small scenario DSL for the hub: a clock, scripted clients, and a fake T3 that answers
//! the hub's calls from canned threads.
#![allow(dead_code)]
use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use t3code_nvim_hub::{ClientId, Corr, Effect, ErrorInfo, Hub, HubConfig, Input, InputKind, Lane, Op};
use t3code_nvim_model::{obj, Env, Get, Obj, ThreadKey};
use t3code_nvim_proto::request::{Hello, Role};
use t3code_nvim_proto::{ErrorKind, Event, Frame, Id, Request, PROTOCOL_VERSION};

pub const VERSION: &str = "0.0.0-test";

pub fn t0() -> DateTime<Utc> {
    "2026-11-29T12:00:00Z".parse().unwrap()
}

pub fn local() -> Env {
    Env { id: "L".into(), label: "here".into(), local: true }
}

pub fn remote() -> Env {
    Env { id: "R".into(), label: "far".into(), local: false }
}

pub fn key(env: &str, t: &str) -> ThreadKey {
    ThreadKey::new(env, t).unwrap()
}

/// A thread row as `t3_thread_list` returns it. `status` drives the state.
pub fn row(tid: &str, status: &str, run: &str, updated: DateTime<Utc>) -> Obj {
    obj(json!({"threadId": tid, "title": format!("title {tid}"), "status": status, "latestRunId": run,
               "updatedAt": updated.to_rfc3339(), "pendingBackgroundTasks": false, "projectId": "p1",
               "itemCount": 0}))
}

/// One T3 call the hub asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub corr: Corr,
    pub env: String,
    pub tool: String,
    pub args: Value,
    pub lane: Lane,
}

/// Canned T3 state.
#[derive(Default, Debug)]
pub struct FakeT3 {
    /// env → rows.
    pub threads: BTreeMap<String, Vec<Obj>>,
    /// key → items.
    pub items: HashMap<ThreadKey, Vec<Value>>,
    /// key → pending requests (`t3_pending_request`): id and its questions.
    pub requests: HashMap<ThreadKey, Vec<(String, Value)>>,
    /// The listing fails for these envs.
    pub list_fails: HashMap<String, ErrorInfo>,
    /// Tools to leave unanswered.
    pub hold: Vec<String>,
    /// Envs running an older T3: no `allProjects`, and rows with `"bad": true` break pages.
    pub legacy: Vec<String>,
    /// Chat reads (not the count probe) fail with this.
    pub read_fail: Option<ErrorInfo>,
    /// An older server: `afterPosition: -1` is refused.
    pub reject_minus_one: bool,
}

pub fn mismatch(tool: &str) -> ErrorInfo {
    ErrorInfo {
        kind: ErrorKind::T3,
        tool: Some(tool.into()),
        message: "did not match this version".into(),
        mismatch: true,
    }
}

impl FakeT3 {
    fn env_of(&self, c: &Call) -> String {
        c.args.get("environmentId").and_then(|v| v.as_str()).unwrap_or("L").to_string()
    }

    /// Answer a call, or `None` to leave it pending.
    pub fn answer(&self, c: &Call) -> Option<Result<Obj, ErrorInfo>> {
        if self.hold.contains(&c.tool) {
            return None;
        }
        let env = self.env_of(c);
        Some(match c.tool.as_str() {
            "t3_project_list" => {
                Ok(obj(json!({"projects": [{"id": "p1", "title": "proj", "workspaceRoot": "/w"}], "nextCursor": null})))
            }
            "t3_thread_list" => {
                if let Some(e) = self.list_fails.get(&env) {
                    return Some(Err(e.clone()));
                }
                let active_only = c.args.get("settled") == Some(&json!(false));
                let rows: Vec<Obj> = self
                    .threads
                    .get(&env)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|r| !(active_only && r.b("settled")))
                    .map(|mut r| {
                        // as T3 does: only `t3_thread_read` has the count and the worktree
                        r.remove("pendingRequestCount");
                        r.remove("worktreePath");
                        r
                    })
                    .collect();
                if !self.legacy.contains(&env) {
                    return Some(Ok(obj(json!({"threads": rows}))));
                }
                if c.args.get("allProjects").is_some_and(|v| v == &json!(true)) {
                    return Some(Err(mismatch("t3_thread_list")));
                }
                let pid = c.args.st("projectId");
                let rows: Vec<Obj> = rows.into_iter().filter(|r| r.st("projectId") == pid).collect();
                let (cur, n) = (c.args.i("cursor").max(0) as usize, c.args.i("limit").max(0) as usize);
                let page: Vec<Obj> = rows.into_iter().skip(cur).take(n).collect();
                if page.iter().any(|r| r.b("bad")) {
                    return Some(Err(mismatch("t3_thread_list")));
                }
                Ok(obj(json!({"threads": page})))
            }
            "t3_thread_read" => {
                let tid = c.args.st("threadId");
                let k = key(&env, tid);
                let thread = self.threads.get(&env).and_then(|r| r.iter().find(|r| r.st("threadId") == tid)).cloned();
                let Some(thread) = thread else {
                    return Some(Err(ErrorInfo {
                        kind: ErrorKind::NotFound,
                        tool: None,
                        message: format!("Thread '{tid}' was not found."),
                        mismatch: false,
                    }));
                };
                if let (Some(e), false) = (&self.read_fail, c.args.i("limit") == 1) {
                    return Some(Err(e.clone()));
                }
                if self.reject_minus_one && c.args.i("afterPosition") < 0 {
                    return Some(Err(ErrorInfo {
                        kind: ErrorKind::T3,
                        tool: Some("t3_thread_read".into()),
                        message: "Expected a non-negative number".into(),
                        mismatch: false,
                    }));
                }
                let items = self.items.get(&k).cloned().unwrap_or_default();
                let mut thread = thread;
                thread.insert("itemCount".into(), (items.len() as i64).into());
                thread.entry("pendingRequestCount").or_insert(0.into());
                thread.entry("worktreePath").or_insert(Value::Null);
                let after = c.args.i("afterPosition");
                let limit = c.args.i("limit").max(0) as usize;
                let page: Vec<Value> = items.iter().filter(|i| i.i("position") > after).take(limit).cloned().collect();
                let more = items.iter().filter(|i| i.i("position") > after).count() > page.len();
                Ok(obj(json!({"thread": thread, "items": page, "hasMore": more})))
            }
            "t3_pending_request" if c.args.st("action") != "respond" => {
                let reqs = self.requests.get(&key(&env, c.args.st("threadId"))).cloned().unwrap_or_default();
                if c.args.st("action") == "list" {
                    Ok(obj(json!({"requests": reqs.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()})))
                } else {
                    let rid = c.args.st("requestId");
                    match reqs.into_iter().find(|(id, _)| id == rid) {
                        Some((_, q)) => Ok(obj(json!({"requestId": rid, "questions": q}))),
                        None => Err(ErrorInfo {
                            kind: ErrorKind::NotFound,
                            tool: None,
                            message: "no such request".into(),
                            mismatch: false,
                        }),
                    }
                }
            }
            _ => Ok(obj(json!({"ok": true}))),
        })
    }
}

/// A transcript item.
pub fn item(id: &str, pos: i64, typ: &str, text: &str) -> Value {
    json!({"itemId": id, "position": pos, "type": typ, "status": "completed", "text": text})
}

/// The scenario driver.
pub struct H {
    pub hub: Hub,
    pub now: DateTime<Utc>,
    pub t3: FakeT3,
    /// Calls not answered yet, in order.
    pub pending: Vec<Call>,
    /// Ops not answered yet.
    pub ops: Vec<(Corr, Op)>,
    /// Every effect so far.
    pub log: Vec<Effect>,
    next_id: i64,
    /// Request id → (client, method), to read replies.
    pub asked: HashMap<i64, (ClientId, String)>,
}

impl H {
    pub fn new() -> H {
        H::with(|_| {})
    }

    pub fn with(f: impl FnOnce(&mut HubConfig<Utc>)) -> H {
        let mut cfg = HubConfig::new(VERSION, 42, Utc);
        cfg.remote_cache_dir = "/cache/remote".into();
        // most scenarios follow only what they open; background followers have their own
        cfg.background_follow = false;
        f(&mut cfg);
        H {
            hub: Hub::new(cfg, t0()),
            now: t0(),
            t3: FakeT3::default(),
            pending: vec![],
            ops: vec![],
            log: vec![],
            next_id: 1,
            asked: HashMap::new(),
        }
    }

    /// Feed one input; collect its effects.
    pub fn input(&mut self, kind: InputKind) -> Vec<Effect> {
        let eff = self.hub.handle(Input::at(self.now, kind));
        for e in &eff {
            match e {
                Effect::CallT3 { corr, env, tool, args, lane, .. } => self.pending.push(Call {
                    corr: *corr,
                    env: env.clone(),
                    tool: tool.clone(),
                    args: args.clone(),
                    lane: *lane,
                }),
                Effect::Ops { corr, op } => self.ops.push((*corr, op.clone())),
                _ => {}
            }
        }
        self.log.extend(eff.iter().cloned());
        eff
    }

    /// Move the clock and tick.
    pub fn advance(&mut self, secs: i64) -> Vec<Effect> {
        self.now += Duration::seconds(secs);
        self.input(InputKind::Tick)
    }

    /// Answer every pending call the fake can, repeatedly; returns all effects meanwhile.
    pub fn serve(&mut self) -> Vec<Effect> {
        let mut out = vec![];
        loop {
            let idx = self.pending.iter().position(|c| self.t3.answer(c).is_some());
            let Some(i) = idx else { return out };
            let c = self.pending.remove(i);
            let result = self.t3.answer(&c).unwrap();
            out.extend(self.input(InputKind::T3Result { corr: c.corr, result }));
        }
    }

    /// [`H::serve`], leaving calls to `tool` pending.
    pub fn serve_except(&mut self, tool: &str) -> Vec<Effect> {
        self.t3.hold.push(tool.to_string());
        let out = self.serve();
        self.t3.hold.retain(|t| t != tool);
        out
    }

    /// Take the first pending call to `tool`.
    pub fn take(&mut self, tool: &str) -> Call {
        let i = self
            .pending
            .iter()
            .position(|c| c.tool == tool)
            .unwrap_or_else(|| panic!("no pending {tool}: {:?}", self.pending));
        self.pending.remove(i)
    }

    /// Answer a call by hand.
    pub fn reply(&mut self, corr: Corr, result: Result<Obj, ErrorInfo>) -> Vec<Effect> {
        self.pending.retain(|c| c.corr != corr);
        self.input(InputKind::T3Result { corr, result })
    }

    /// Start with these machines.
    pub fn envs(&mut self, envs: Vec<Env>) -> Vec<Effect> {
        self.input(InputKind::EnvsLoaded { envs })
    }

    /// Connect a client and say hello.
    pub fn connect(&mut self, client: ClientId, role: Role) -> Vec<Effect> {
        self.connect_with(client, role, None, None)
    }

    pub fn connect_with(
        &mut self,
        client: ClientId,
        role: Role,
        key: Option<ThreadKey>,
        pane: Option<u32>,
    ) -> Vec<Effect> {
        let mut out = self.input(InputKind::ClientConnected { client });
        let zellij = pane.map(|p| t3code_nvim_proto::request::Zellij { session: "s".into(), pane_id: p });
        let hello = Hello { role, version: VERSION.into(), protocol: PROTOCOL_VERSION, pid: 1, zellij, key };
        out.extend(self.req(client, Request::Hello(hello)));
        out
    }

    /// Send a request from a client.
    pub fn req(&mut self, client: ClientId, r: Request) -> Vec<Effect> {
        let id = self.next_id;
        self.next_id += 1;
        self.asked.insert(id, (client, r.method().to_string()));
        let frame = r.to_frame(Id::Num(id));
        self.input(InputKind::ClientFrame { client, frame })
    }

    /// A raw request frame (any method and params), with a fresh id.
    pub fn raw(&mut self, client: ClientId, method: &str, params: Value) -> Vec<Effect> {
        let id = self.next_id;
        self.next_id += 1;
        self.asked.insert(id, (client, method.to_string()));
        let frame = Frame::Request { id: Id::Num(id), method: method.into(), params: Some(params) };
        self.input(InputKind::ClientFrame { client, frame })
    }

    /// Parse a request from JSON params.
    pub fn req_json(&mut self, client: ClientId, method: &str, params: Value) -> Vec<Effect> {
        self.req(client, Request::parse(method, Some(params)).unwrap())
    }

    pub fn gone(&mut self, client: ClientId) -> Vec<Effect> {
        self.input(InputKind::ClientGone { client })
    }
}

/// Frames sent to a client.
pub fn frames_to(eff: &[Effect], client: ClientId) -> Vec<Frame> {
    eff.iter()
        .filter_map(|e| match e {
            Effect::Send { client: c, frame } if *c == client => Some(frame.clone()),
            _ => None,
        })
        .collect()
}

/// Events sent to a client.
pub fn events_to(eff: &[Effect], client: ClientId) -> Vec<Event> {
    frames_to(eff, client).iter().filter_map(|f| Event::from_frame(f).ok().flatten()).collect()
}

/// Replies (ok or error) sent to a client.
pub fn replies_to(eff: &[Effect], client: ClientId) -> Vec<Result<Value, t3code_nvim_proto::RpcError>> {
    frames_to(eff, client)
        .into_iter()
        .filter_map(|f| match f {
            Frame::Response { outcome, .. } => Some(outcome),
            _ => None,
        })
        .collect()
}

/// What a key's chat got, in order, as short strings: each item's text lines, then
/// `<path> -> <local>` for its images and `sent <local>` for the images sent with it;
/// `── <label>` for a transition.
pub fn appended(evs: &[Event], k: &ThreadKey) -> Vec<String> {
    evs.iter()
        .filter_map(|e| match e {
            Event::Item(i) if &i.key == k => Some(item_strings(&i.item)),
            Event::Transition(t) if &t.key == k => Some(vec![format!("── {}", t.label)]),
            _ => None,
        })
        .flatten()
        .collect()
}

/// One item as [`appended`] shows it.
pub fn item_strings(it: &t3code_nvim_proto::event::Item) -> Vec<String> {
    let mut out: Vec<String> = it.text.split('\n').map(String::from).collect();
    out.extend(it.images.iter().map(|i| format!("{} -> {}", i.path, i.local)));
    out.extend(it.sent.iter().map(|l| format!("sent {l}")));
    out
}

/// The texts of a `thread.more` reply's items.
pub fn more_texts(r: &Value) -> Vec<String> {
    r["items"]
        .as_array()
        .map(|a| a.iter().map(|i| i["text"].as_str().unwrap_or("").to_string()).collect())
        .unwrap_or_default()
}

/// Inbox effects, as short strings: `track k`, `signal k TurnStart`, `seen k`, `retire k`.
pub fn inbox(eff: &[Effect]) -> Vec<String> {
    eff.iter()
        .filter_map(|e| match e {
            Effect::InboxTrack { key, .. } => Some(format!("track {key}")),
            Effect::InboxSignal { key, attention } => Some(format!("signal {key} {}", att(attention))),
            Effect::InboxSeen { key } => Some(format!("seen {key}")),
            Effect::InboxRetire { key } => Some(format!("retire {key}")),
            _ => None,
        })
        .collect()
}

pub fn att(a: &t3code_nvim_signals::Attention) -> String {
    use t3code_nvim_signals::Attention::*;
    match a {
        TurnStart { .. } => "TurnStart".into(),
        TurnEnd { ok } => format!("TurnEnd({ok})"),
        NeedsYou { body, .. } => format!("NeedsYou({body})"),
        Bell => "Bell".into(),
        Clear => "Clear".into(),
    }
}

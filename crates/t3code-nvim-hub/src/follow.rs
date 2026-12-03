//! Shared followers: one `t3code_nvim_follow::Follower` per followed thread, whatever the number of
//! clients showing it.
//!
//! - Each follower keeps a **backlog** of the chat events it produced (header, items, state
//!   lines, images), each with the key's `seq`, so a second client, or a client that
//!   reconnects, gets the same chat. `thread.open{since}` resumes after `since` when the
//!   backlog still covers it, else the client gets `reset{key, seq}` and the whole backlog.
//! - Items are kept raw and resolved (their images) on first send; the client draws them.
//! - At most one read is outstanding. Each follower has a **generation**: a result for an
//!   older one (the thread was closed and reopened, or the follower stopped) is dropped, and
//!   the follower's own `ReadRequest::seq` drops results it no longer waits for.
//! - A follower outlives its last subscriber by `follower_linger` (a quick reopen keeps its
//!   backlog), then stops. It doesn't poll while nobody watches.
//! - **Background followers**: every active (not settled) thread in the list gets one, so
//!   opening it shows the chat at once. With nobody watching it reads only when the list says
//!   the thread changed (its `updatedAt`), not on its own timer; it lingers out like any other
//!   once the thread settles or leaves the list. Settled threads are still read on open.
use crate::calls::{Call, Reply, TIMEOUT};
use crate::clients::Sub;
use crate::io::{ErrorInfo, Lane};
use crate::{dur, ClientId, Corr, Hub};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use t3code_nvim_follow::{Config, Follower, Meta as FMeta, Next, Phase, ReadError, ReadRequest, ThreadEvent};
use t3code_nvim_model::children::roll_up;
use t3code_nvim_model::{Env, Get, Obj, State, ThreadKey};
use t3code_nvim_proto::event::{Item, ItemEvent, KeySeq, Meta, Reset, StateEvent, Transition};
use t3code_nvim_proto::request::{ThreadMore, ThreadOpen};
use t3code_nvim_proto::response::More;
use t3code_nvim_proto::secret::SecretAsk;
use t3code_nvim_proto::{Event, ProtoError};

/// How many consecutive failed polls between two `error` events (the first always goes out).
const ERROR_EVERY: u32 = 20;

/// The most JSON a `thread.more` reply's items take (a frame is at most 1 MiB): older items
/// past it are left for the next page.
const MORE_BYTES: usize = 768 * 1024;

/// How many `not_found` reads in a row make a followed thread gone (one could be a hiccup).
const GONE_AFTER: u32 = 2;

/// A backlog entry.
#[derive(Clone, Debug)]
pub(crate) enum Stored {
    /// A ready event.
    Ev(Event),
    /// An item, resolved on demand: `cache` holds it as sent (images resolved).
    Item { seq: u64, item: Value, phase: Phase, cache: Option<Item> },
}

impl Stored {
    fn seq(&self) -> u64 {
        match self {
            Stored::Ev(e) => e.key_seq().map(|(_, s)| s).unwrap_or(0),
            Stored::Item { seq, .. } => *seq,
        }
    }
}

/// One followed thread.
#[derive(Debug)]
pub(crate) struct Follow {
    pub env: Env,
    pub f: Follower,
    pub gen: u64,
    pub outstanding: Option<Corr>,
    pub next_poll: DateTime<Utc>,
    pub subs: BTreeSet<ClientId>,
    pub idle_since: Option<DateTime<Utc>>,
    pub backlog: VecDeque<Stored>,
    /// Events after this seq are all in the backlog.
    pub floor: u64,
    pub errors: u32,
    /// The last complete poll found it settled (`settled` was sent).
    pub settled: bool,
    /// This poll saw `ThreadEvent::Settled`.
    poll_settled: bool,
    /// No poll has completed yet: reads go on the interactive lane.
    first: bool,
    /// The position of the first item the follower read (where `thread.more` starts).
    start: Option<i64>,
    /// `not_found` reads in a row.
    not_found: u32,
    /// T3 no longer has the thread (deleted): the chat was told once, and it isn't read again.
    pub gone: bool,
    /// Kept by the list: the thread is active, so the follower stays without subscribers.
    pub bg: bool,
    /// Background only: the list saw a change the follower hasn't read yet.
    stale: bool,
    /// The row's `updatedAt` the follower last heard of from the list.
    stamp: String,
    /// Secret cards shown open and not seen answered yet, by item id (`questions` lists them).
    pub secrets: BTreeMap<String, SecretAsk>,
    /// Open questions and their requests, read ahead for `questions` (see `crate::questions`).
    pub questions: crate::questions::Pending,
}

impl<Tz: TimeZone> Hub<Tz> {
    pub(crate) fn thread_open(&mut self, reply: Reply, p: ThreadOpen) {
        let client = reply.client;
        let key = p.key.clone();
        let fresh = !self.follows.contains_key(&key);
        if fresh {
            let history = p.history.map(i64::from).unwrap_or(self.cfg.history);
            self.new_follow(&key, history, true);
        }
        let Some(c) = self.clients.get_mut(&client) else { return };
        let already = c.threads.contains_key(&key);
        c.threads.entry(key.clone()).or_insert_with(Sub::default);
        let last_sent = c.last_seq.get(&key.to_string()).copied().unwrap_or(0);
        let now = self.now;
        let fl = self.follows.get_mut(&key).expect("inserted above");
        if fl.subs.is_empty() && fl.bg {
            // a background follower only read on list changes: catch up now
            fl.next_poll = fl.next_poll.min(now);
        }
        fl.subs.insert(client);
        fl.idle_since = None;
        self.reply_ok(&reply, crate::io::empty());
        let head = self.head(&key);
        let floor = self.follows[&key].floor;
        // resume only a chat this client isn't showing, from a seq the backlog still covers and
        // that isn't older than what it was already sent
        let resume = p.since.filter(|&s| !already && !fresh && s >= floor && s <= head && last_sent <= s);
        match resume {
            Some(since) => self.replay(client, &key, since),
            None => {
                if self.notify(client, Event::Reset(Reset { key: Some(key.clone()), seq: Some(head) })) {
                    self.replay(client, &key, 0);
                }
            }
        }
        if self.follows[&key].outstanding.is_none() && self.follows[&key].next_poll <= self.now {
            self.start_poll(&key);
        }
        self.flush_fetches();
    }

    fn new_follow(&mut self, key: &ThreadKey, history: i64, first: bool) {
        let env = self.env_of(key.env());
        let gen = self.next_gen;
        self.next_gen += 1;
        let floor = self.head(key);
        self.follows.insert(
            key.clone(),
            Follow {
                f: Follower::new(Config { env: env.clone(), history }),
                env,
                gen,
                outstanding: None,
                next_poll: self.now,
                subs: BTreeSet::new(),
                idle_since: None,
                backlog: VecDeque::new(),
                floor,
                errors: 0,
                settled: false,
                poll_settled: false,
                first,
                start: None,
                not_found: 0,
                gone: false,
                bg: false,
                stale: false,
                stamp: String::new(),
                secrets: BTreeMap::new(),
                questions: Default::default(),
            },
        );
    }

    /// A machine's listing is in: keep a background follower on each of its active threads,
    /// mark the ones whose row changed for a read, and let go of the ones no longer active.
    pub(crate) fn background_follow(&mut self, env_id: &str) {
        if !self.cfg.background_follow {
            return;
        }
        let rows = self.envs.iter().find(|e| e.env.id == env_id).map(|e| e.rows.as_slice()).unwrap_or_default();
        let active: BTreeMap<ThreadKey, String> = rows
            .iter()
            .filter(|r| r.st("relationshipToParent") != "subagent" && r.st("state") != "settled")
            .filter_map(|r| Some((ThreadKey::of(r).ok()?, r.st("updatedAt").to_string())))
            .collect();
        self.let_go(env_id, |k, f| f.gone || !active.contains_key(k));
        for (k, stamp) in active {
            if !self.follows.contains_key(&k) {
                // on the poll lane: nobody is waiting for it yet
                self.new_follow(&k, self.cfg.history, false);
            }
            let Some(f) = self.follows.get_mut(&k) else { continue };
            if f.gone {
                continue;
            }
            f.bg = true;
            f.idle_since = None;
            if f.stamp != stamp {
                f.stamp = stamp;
                f.stale = true;
            }
        }
        self.follow_tick();
    }

    /// A machine left the environment list: its threads aren't kept in the background any more.
    pub(crate) fn background_follow_drop(&mut self, env_id: &str) {
        self.let_go(env_id, |_, _| true);
    }

    /// Stop keeping `env_id`'s background followers that `which` picks; they linger out once
    /// nobody watches them.
    fn let_go(&mut self, env_id: &str, which: impl Fn(&ThreadKey, &Follow) -> bool) {
        let now = self.now;
        for (k, f) in self.follows.iter_mut() {
            if f.bg && k.env() == env_id && which(k, f) {
                f.bg = false;
                f.stale = false;
                if f.subs.is_empty() {
                    f.idle_since = Some(now);
                }
            }
        }
    }

    /// Send the backlog after `since` to one client.
    fn replay(&mut self, client: ClientId, key: &ThreadKey, since: u64) {
        let n = self.follows.get(key).map(|f| f.backlog.len()).unwrap_or(0);
        for i in 0..n {
            let Some(ev) = self.backlog_event(key, i, since) else { continue };
            if !self.notify(client, ev) {
                return; // overflowed: the client starts over
            }
        }
    }

    /// Backlog entry `i` as an event, if it is after `since`.
    fn backlog_event(&mut self, key: &ThreadKey, i: usize, since: u64) -> Option<Event> {
        let Hub { follows, images, .. } = self;
        let fl = follows.get_mut(key)?;
        let env = fl.env.clone();
        let st = fl.backlog.get_mut(i)?;
        if st.seq() <= since {
            return None;
        }
        match st {
            Stored::Ev(e) => Some(e.clone()),
            Stored::Item { seq, item, phase, cache } => {
                let item = cache.get_or_insert_with(|| images.resolve_item(&env, key, item, *phase)).clone();
                Some(Event::Item(ItemEvent { key: key.clone(), seq: *seq, item }))
            }
        }
    }

    pub(crate) fn thread_close(&mut self, reply: Reply, key: ThreadKey) {
        let client = reply.client;
        if let Some(c) = self.clients.get_mut(&client) {
            c.threads.remove(&key);
        }
        self.unsubscribe(client, &key);
        self.reply_ok(&reply, crate::io::empty());
    }

    /// Take a client off a follower.
    pub(crate) fn unsubscribe(&mut self, client: ClientId, key: &ThreadKey) {
        if let Some(fl) = self.follows.get_mut(key) {
            fl.subs.remove(&client);
            if fl.subs.is_empty() && !fl.bg {
                fl.idle_since = Some(self.now);
            }
        }
    }

    pub(crate) fn thread_more(&mut self, reply: Reply, p: ThreadMore) {
        let key = p.key.clone();
        let from_sub = self.clients.get(&reply.client).and_then(|c| c.threads.get(&key)).and_then(|s| s.more_before);
        let start = self.follows.get(&key).and_then(|f| f.start);
        // `before: 0` means "before what this client has": its last `thread.more`, else where
        // the follower started
        let before = if p.before > 0 { p.before as i64 } else { from_sub.or(start).unwrap_or(0) };
        if before <= 0 {
            return self.reply_with(&reply, &More { items: vec![], first: 0 });
        }
        // `-1` (from the very first item) only where the server is known to take it: older
        // linked servers reject it, and then item 0 can't be read at all
        let fell_back = self.follows.get(&key).map(|f| f.f.fell_back()).unwrap_or(true);
        let floor = if fell_back { 0 } else { -1 };
        let after = (before - 1 - self.cfg.more_page).max(floor);
        self.more_read(reply, key, after, before);
    }

    fn more_read(&mut self, reply: Reply, key: ThreadKey, after: i64, before: i64) {
        let limit = (before - 1 - after).max(0);
        if limit == 0 {
            return self.reply_with(&reply, &More { items: vec![], first: 0 });
        }
        let args = read_args(&key, after, limit);
        let call = Call::More { reply, key: key.clone(), after, before };
        self.call_t3(key.env(), "t3_thread_read", args, TIMEOUT, Lane::Interactive, call);
    }

    pub(crate) fn more_result(
        &mut self,
        reply: Reply,
        key: ThreadKey,
        after: i64,
        before: i64,
        result: Result<Obj, ErrorInfo>,
    ) {
        let d = match result {
            Ok(d) => d,
            // a server that wasn't known to take -1 and doesn't: go on from 0 (as the follower does)
            Err(_) if after < 0 && !self.follows.get(&key).is_some_and(|f| f.f.minus_one_ok()) => {
                return self.more_read(reply, key, 0, before);
            }
            Err(e) => return self.reply_err(&reply, e.to_proto()),
        };
        let env = self.env_of(key.env());
        let mut read: Vec<Value> =
            d.arr("items").into_iter().filter(|it| it.i("position") < before && it.i("position") > after).collect();
        read.sort_by_key(|it| it.i("position"));
        // newest first, while the reply stays well under a frame; the rest is the next page's
        let (mut items, mut size, mut cut) = (vec![], 0, false);
        for it in read.iter().rev() {
            // measured on the raw item, so an item left for the next page isn't resolved (no
            // image fetches for what isn't shown)
            size += serde_json::to_string(it).map(|j| j.len()).unwrap_or(0);
            if size > MORE_BYTES && !items.is_empty() {
                cut = true;
                break;
            }
            items.push((it.i("position"), self.images.resolve_item(&env, &key, it, Phase::Final)));
        }
        items.reverse();
        let first = items.first().map(|(p, _)| *p).unwrap_or(before);
        let items: Vec<Item> = items.into_iter().map(|(_, it)| it).collect();
        // read down to the start: nothing older is left
        let first = if after <= 0 && !cut { 0 } else { first };
        if let Some(s) = self.clients.get_mut(&reply.client).and_then(|c| c.threads.get_mut(&key)) {
            s.more_before = Some(first);
        }
        self.reply_with(&reply, &More { items, first: first.max(0) as u64 });
        self.flush_fetches();
    }

    /// Start a poll of a followed thread (one at a time).
    pub(crate) fn start_poll(&mut self, key: &ThreadKey) {
        let Some(fl) = self.follows.get_mut(key) else { return };
        if fl.outstanding.is_some() || fl.gone {
            return;
        }
        fl.poll_settled = false;
        fl.stale = false;
        let req = fl.f.start_poll();
        let lane = if fl.first { Lane::Interactive } else { Lane::Poll };
        self.issue_read(key, req, lane);
    }

    fn issue_read(&mut self, key: &ThreadKey, req: ReadRequest, lane: Lane) {
        let Some(fl) = self.follows.get(key) else { return };
        let gen = fl.gen;
        let args = read_args(key, req.after_position, req.limit);
        let call = Call::FollowRead { key: key.clone(), gen, req, lane };
        let corr = self.call_t3(key.env(), "t3_thread_read", args, TIMEOUT, lane, call);
        if let Some(fl) = self.follows.get_mut(key) {
            fl.outstanding = Some(corr);
            if fl.start.is_none() && req.limit != 1 {
                fl.start = Some(req.after_position + 1);
            }
        }
    }

    pub(crate) fn follow_result(
        &mut self,
        corr: Corr,
        key: ThreadKey,
        gen: u64,
        req: ReadRequest,
        lane: Lane,
        result: Result<Obj, ErrorInfo>,
    ) {
        let now = self.now;
        let Some(fl) = self.follows.get_mut(&key) else { return }; // stopped since
        if fl.gen != gen || fl.outstanding != Some(corr) {
            return; // an older follower's read
        }
        fl.outstanding = None;
        let not_found = matches!(&result, Err(e) if e.kind == t3code_nvim_proto::ErrorKind::NotFound);
        fl.not_found = if not_found { fl.not_found + 1 } else { 0 };
        // what the old watcher fell back from: any failure of a read from -1
        let kind = if req.after_position < 0 { ReadError::Rejected } else { ReadError::Transient };
        let step = fl.f.on_read(req, result.as_ref().map_err(|_| kind), now);
        for ev in step.events {
            self.follow_event(&key, ev);
        }
        match step.next {
            Next::Read(r) => self.issue_read(&key, r, lane),
            Next::Done | Next::Stale => {
                let Some(fl) = self.follows.get_mut(&key) else { return };
                fl.first = false;
                fl.errors = 0;
                fl.next_poll = now + dur(fl.f.interval(now));
                let unsettled = !fl.poll_settled && fl.settled && matches!(step.next, Next::Done);
                if unsettled {
                    fl.settled = false;
                }
                self.questions_poll_done(&key);
            }
            Next::Failed if self.follows.get(&key).is_some_and(|f| f.not_found >= GONE_AFTER) => self.follow_gone(&key),
            // the first `not_found`: say nothing until the next read confirms it
            Next::Failed if not_found => {
                let Some(fl) = self.follows.get_mut(&key) else { return };
                fl.first = false;
                fl.stale = fl.bg; // confirm it on the next due poll, even with nobody watching
                fl.next_poll = now + dur(fl.f.interval(now));
            }
            Next::Failed => {
                let Some(fl) = self.follows.get_mut(&key) else { return };
                fl.first = false;
                fl.stale = fl.bg; // a background read retries after the interval
                fl.errors += 1;
                fl.next_poll = now + dur(fl.f.interval(now));
                let say = fl.errors == 1 || fl.errors % ERROR_EVERY == 0;
                let subs: Vec<ClientId> = fl.subs.iter().copied().collect();
                if say {
                    let e =
                        result.err().unwrap_or_else(|| ErrorInfo::new(t3code_nvim_proto::ErrorKind::T3, "read failed"));
                    let seq = self.seq(&key);
                    let ev = Event::error(Some((key.clone(), seq)), &e.to_proto());
                    for c in subs {
                        self.notify(c, ev.clone());
                    }
                }
            }
        }
        self.flush_fetches();
    }

    /// T3 no longer has a followed thread: tell its chats once (kept in the backlog, so a
    /// reopen hears it too) and stop reading it. A fresh `thread.open` after the follower
    /// lingered out tries again.
    fn follow_gone(&mut self, key: &ThreadKey) {
        let Some(fl) = self.follows.get_mut(key) else { return };
        fl.first = false;
        fl.gone = true;
        let machine = if fl.env.local { String::new() } else { format!(" on {}", fl.env.label) };
        let msg =
            format!("this thread is gone: T3{machine} no longer has it (deleted?). The chat stopped following it.");
        let seq = self.seq(key);
        let e = ProtoError::new(t3code_nvim_proto::ErrorKind::NotFound, msg);
        self.push(key, Stored::Ev(Event::error(Some((key.clone(), seq)), &e)));
    }

    /// Tell the chat the thread's state: its own, rolled up with its children's
    /// (`t3code_nvim_model::children`).
    fn push_state(&mut self, key: &ThreadKey, state: State, detail: String, title: String) {
        let state = roll_up(state, self.child_busy(key));
        let seq = self.seq(key);
        let s = state.style();
        let ev = StateEvent {
            key: key.clone(),
            seq,
            state,
            glyph: s.glyph.into(),
            label: s.label.into(),
            detail,
            title: Some(title),
        };
        self.push(key, Stored::Ev(Event::State(ev)));
    }

    /// A child of a followed thread started or ended: its chat gets the state again, when the
    /// rollup changes it.
    pub(crate) fn follow_state_again(&mut self, key: &ThreadKey) {
        let Some(fl) = self.follows.get(key) else { return };
        let Some(own) = fl.f.state() else { return };
        if roll_up(own, true) == own {
            return;
        }
        let detail =
            if own == State::Running { fl.f.running_label().unwrap_or_default().to_string() } else { String::new() };
        let title = fl.f.thread().s("title").unwrap_or("untitled").to_string();
        self.push_state(key, own, detail, title);
    }

    fn follow_event(&mut self, key: &ThreadKey, ev: ThreadEvent) {
        match ev {
            ThreadEvent::Header(m) => {
                let seq = self.seq(key);
                let env = self.follows.get(key).map(|f| f.env.clone()).unwrap_or_else(|| self.env_of(key.env()));
                self.push(key, Stored::Ev(Event::Meta(meta(key, seq, &env, m))));
            }
            ThreadEvent::Item { item, phase } => {
                if let Some(fl) = self.follows.get_mut(key) {
                    track_secret(&mut fl.secrets, key, &item, phase);
                }
                self.questions_item(key, &item, phase);
                let seq = self.seq(key);
                self.push(key, Stored::Item { seq, item, phase, cache: None });
            }
            ThreadEvent::Transition { new, initial, thread, .. } => {
                self.observe_row(key, &thread);
                if !initial {
                    let seq = self.seq(key);
                    let label = new.style().label.to_string();
                    self.push(
                        key,
                        Stored::Ev(Event::Transition(Transition { key: key.clone(), seq, state: new, label })),
                    );
                }
            }
            ThreadEvent::State { state, detail, title } => self.push_state(key, state, detail, title),
            ThreadEvent::Settled => {
                let Some(fl) = self.follows.get_mut(key) else { return };
                fl.poll_settled = true;
                if !fl.settled {
                    fl.settled = true;
                    let seq = self.seq(key);
                    self.push(key, Stored::Ev(Event::Settled(KeySeq { key: key.clone(), seq })));
                }
            }
        }
    }

    /// Add to a follower's backlog and send to its subscribers.
    pub(crate) fn push(&mut self, key: &ThreadKey, st: Stored) {
        let cap = self.cfg.backlog.max(1);
        let Some(fl) = self.follows.get_mut(key) else { return };
        fl.backlog.push_back(st);
        while fl.backlog.len() > cap {
            if let Some(old) = fl.backlog.pop_front() {
                fl.floor = fl.floor.max(old.seq());
            }
        }
        let i = fl.backlog.len() - 1;
        let subs: Vec<ClientId> = fl.subs.iter().copied().collect();
        for c in subs {
            // the backlog may have been trimmed by a send's overflow; look it up again
            let n = self.follows.get(key).map(|f| f.backlog.len()).unwrap_or(0);
            if i >= n {
                break;
            }
            if let Some(ev) = self.backlog_event(key, i, 0) {
                self.notify(c, ev);
            }
        }
    }

    /// The user sent something: poll fast, and soon.
    pub(crate) fn bump(&mut self, key: &ThreadKey) {
        let now = self.now;
        if let Some(fl) = self.follows.get_mut(key) {
            fl.f.bump(now);
            fl.next_poll = fl.next_poll.min(now);
        }
    }

    /// A follower that polls now when due: someone watches it, or it is in the background and
    /// the list saw a change.
    fn wants_poll(f: &Follow) -> bool {
        f.outstanding.is_none() && !f.gone && (!f.subs.is_empty() || (f.bg && f.stale))
    }

    /// Timers: stop followers nobody watches any more, start polls that are due.
    pub(crate) fn follow_tick(&mut self) {
        let now = self.now;
        let linger = dur(self.cfg.follower_linger);
        self.follows.retain(|_, f| !(f.subs.is_empty() && !f.bg && f.idle_since.is_some_and(|t| t + linger <= now)));
        let due: Vec<ThreadKey> = self
            .follows
            .iter()
            .filter(|(_, f)| Self::wants_poll(f) && f.next_poll <= now)
            .map(|(k, _)| k.clone())
            .collect();
        for k in due {
            self.start_poll(&k);
        }
    }

    /// The earliest follower deadline.
    pub(crate) fn follow_deadline(&self) -> Option<DateTime<Utc>> {
        let linger = dur(self.cfg.follower_linger);
        self.follows
            .values()
            .filter_map(|f| {
                if f.subs.is_empty() && !f.bg {
                    f.idle_since.map(|t| t + linger)
                } else if Self::wants_poll(f) {
                    Some(f.next_poll)
                } else {
                    None
                }
            })
            .min()
    }

    /// A follower's machine is known now (or was relabelled): use it, and show the chat's
    /// header again with it.
    pub(crate) fn follow_env(&mut self, key: &ThreadKey, env: Env) {
        let Some(f) = self.follows.get_mut(key) else { return };
        if f.env == env {
            return;
        }
        f.f.set_env(env.clone());
        f.env = env.clone();
        let last = f.backlog.iter().rev().find_map(|s| match s {
            Stored::Ev(Event::Meta(m)) => Some(m.clone()),
            _ => None,
        });
        if let Some(mut m) = last {
            m.seq = self.seq(key);
            m.machine = env.label.clone();
            m.local = env.local;
            self.push(key, Stored::Ev(Event::Meta(m)));
        }
    }
}

fn meta(key: &ThreadKey, seq: u64, env: &Env, m: FMeta) -> Meta {
    Meta {
        key: key.clone(),
        seq,
        title: Some(m.title.unwrap_or_else(|| "untitled".into())),
        machine: env.label.clone(),
        local: env.local,
        model: m.model,
        worktree: m.worktree,
        link: m.link,
    }
}

/// `t3_thread_read`'s arguments, as the bridge sent them.
pub(crate) fn read_args(key: &ThreadKey, after: i64, limit: i64) -> Value {
    json!({"environmentId": key.env(), "threadId": key.thread(), "view": "activity",
           "maxCharsPerItem": 20000, "afterPosition": after, "limit": limit})
}

/// Keep `open` to the secret cards the transcript shows unanswered: one shown as an open ask is
/// added; once it shows final (answered, declined, cancelled with its run) it goes.
pub(crate) fn track_secret(
    open: &mut BTreeMap<String, SecretAsk>,
    key: &ThreadKey,
    item: &serde_json::Value,
    phase: Phase,
) {
    if item.st("type") != "secret_request" {
        return;
    }
    let item_id = item.st("itemId").to_string();
    if item_id.is_empty() {
        return;
    }
    match phase {
        Phase::Ask => {
            let thread_id = item.s("sourceThreadId").filter(|s| !s.is_empty()).unwrap_or(key.thread()).to_string();
            let label = item.s("title").filter(|s| !s.trim().is_empty()).map(String::from);
            open.insert(item_id.clone(), SecretAsk { item_id, thread_id, label });
        }
        Phase::Final | Phase::AnsweredAsk => {
            open.remove(&item_id);
        }
    }
}

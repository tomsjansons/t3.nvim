//! t3code-nvim's pure thread follower: the state machine behind each thread the daemon follows.
//!
//! It never reads anything itself. The caller asks [`Follower::next_read`] what to fetch, runs
//! `t3_thread_read` with that `afterPosition`/`limit`, and hands the result (or the failure) to
//! [`Follower::on_read`] together with `now`. Out come [`ThreadEvent`]s: the header, items that
//! are ready to show, state changes and transitions. Then [`Step::next`] says whether to read
//! another page now, or whether this poll is over.
//!
//! ```text
//! start_poll ─► next_read ─► (caller reads) ─► on_read ─► Step{events, next}
//!                   ▲                                         │
//!                   └──────────── Next::Read ◄────────────────┘   Next::Done | Next::Failed
//! ```
//!
//! **Rendering stays outside.** Items come out as [`ThreadEvent::Item`] with a [`Phase`]; the
//! caller renders them (markdown for Neovim, with its own image lookups
//! and verbosity). That keeps this crate free of terminal widths and image resolvers, keeps the
//! bookkeeping (what was printed, and as what) testable without any rendering, and lets the
//! daemon hand raw items to clients that render for themselves.
//!
//! The quirks of the old watcher are kept: the `read(0, 1)` count probe that places the initial
//! cursor `history` items back (older linked servers reject the "newest first" form), the `-1`
//! cursor ("from the very first item") falling back to `0` when an older server rejects it, the
//! 30-item tail kept for [`t3code_nvim_model::tail_state`]. Transitions are reported raw; the "short
//! turn between polls" reading lives in one place, `t3code_nvim_signals::effective_prev`.
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;
use t3code_nvim_model::text::one_line;
use t3code_nvim_model::{needs_tail, norm, obj, set_state, set_tail, tail_state, Env, Get, Obj, State};
use t3code_nvim_render::{is_ask, is_final};

/// Seconds between polls of a thread on this machine while it is busy.
pub const LOCAL_POLL: f64 = 1.0;
/// Seconds between polls of a thread on a linked machine (over the relay) while it is busy.
pub const REMOTE_POLL: f64 = 3.0;
/// Idle threads are polled this many times less often.
pub const IDLE_FACTOR: f64 = 3.0;
/// How long a [`Follower::bump`] keeps polling fast.
pub const BUMP: Duration = Duration::from_secs(60);
/// Items per page.
pub const PAGE: i64 = 100;
/// How many of the latest items are kept for [`t3code_nvim_model::tail_state`].
pub const TAIL_ITEMS: usize = 30;

/// What to follow and how.
#[derive(Clone, Debug)]
pub struct Config {
    /// The thread's machine (rows are normalized with it; remote ones poll slower).
    pub env: Env,
    /// How many items before the newest the first read starts at.
    pub history: i64,
}

/// One `t3_thread_read` to run: items after `after_position` (`-1` = from the very first), at
/// most `limit` of them. Hand it back to [`Follower::on_read`] with the result: a request from
/// before a [`Follower::reset`], [`Follower::start_poll`] or a later read is stale, and its
/// result is ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadRequest {
    /// The read's `afterPosition`.
    pub after_position: i64,
    /// The read's `limit`.
    pub limit: i64,
    /// Which read this is, for dropping stale results.
    pub seq: u64,
}

/// Why a read failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// The server refused the request itself (an older server rejecting `afterPosition: -1`).
    /// Only this triggers the `-1` → `0` fallback.
    Rejected,
    /// Anything else (network, relay, timeout): the poll fails and is retried later.
    Transient,
}

/// What the follower wants after a read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// Read this right away; the poll goes on.
    Read(ReadRequest),
    /// The poll is complete. Sleep [`Follower::interval`], then [`Follower::start_poll`].
    Done,
    /// The read failed and the poll is over; the caller reports its error. Polling again later
    /// resumes where the last good read left off.
    Failed,
    /// The result belonged to a stale [`ReadRequest`] and was ignored.
    Stale,
}

/// The outcome of one [`Follower::on_read`].
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    /// What happened, in order.
    pub events: Vec<ThreadEvent>,
    /// What to do next.
    pub next: Next,
}

/// Why an item is ready to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Phase {
    /// An open question (or secret/link request): show it now, it won't be final until answered.
    Ask,
    /// A finished item, shown for the first time.
    Final,
    /// A question shown earlier as [`Phase::Ask`] is now final: it was answered.
    AnsweredAsk,
}

/// The thread's header fields.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Meta {
    /// `title` (callers show "untitled" when absent).
    pub title: Option<String>,
    /// `model`.
    pub model: Option<String>,
    /// `worktreePath`.
    pub worktree: Option<String>,
    /// `link`.
    pub link: Option<String>,
}

impl Meta {
    fn of(t: &Obj) -> Meta {
        let s = |k: &str| t.s(k).map(String::from);
        Meta { title: s("title"), model: s("model"), worktree: s("worktreePath"), link: s("link") }
    }
}

/// Something the caller should show or act on.
#[derive(Clone, Debug, PartialEq)]
pub enum ThreadEvent {
    /// The thread's header, once per initial poll (first page).
    Header(Meta),
    /// An item to render and show.
    Item {
        /// The raw T3 item.
        item: Value,
        /// Why it is shown now.
        phase: Phase,
    },
    /// The state or the latest run changed (also on the first page, from `old: None`). Raw:
    /// reading a finished turn with a new run id as a short turn between polls is
    /// `t3code_nvim_signals::effective_prev`'s job.
    Transition {
        /// The previous state, as last seen.
        old: Option<State>,
        /// The new state.
        new: State,
        /// The previous `latestRunId`.
        prev_run_id: Option<String>,
        /// The new `latestRunId`.
        run_id: Option<String>,
        /// During an initial poll (nothing changed: this is what the thread already was).
        initial: bool,
        /// The normalized thread row.
        thread: Obj,
    },
    /// The status line changed: the state, or what a running turn is doing.
    State {
        /// The state.
        state: State,
        /// While running: what the newest open item is doing, one line of ≤ 80 chars.
        detail: String,
        /// The thread's title, "untitled" when absent.
        title: String,
    },
    /// At the end of every complete poll that finds the thread settled.
    Settled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Printed {
    Ask,
    Final,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase0 {
    /// Next read is the `read(0, 1)` count probe.
    Probe,
    /// Next read is a page.
    Page,
}

/// The follower of one thread. See the crate docs for the read loop.
#[derive(Clone, Debug)]
pub struct Follower {
    cfg: Config,
    phase: Phase0,
    /// This poll started with the probe (header, no "──" lines) and is still on its first page.
    initial: bool,
    /// `afterPosition` the next poll starts at: never past an unfinished item.
    cursor: i64,
    /// `afterPosition` of the next page in this poll.
    page_cursor: i64,
    /// Lowest position of an unfinished item seen in this poll.
    open_min: Option<i64>,
    printed: HashMap<String, Printed>,
    running: Vec<(String, String)>,
    tail_items: Vec<Value>,
    last_state: Option<State>,
    last_run: Option<String>,
    last_status: Option<(State, String)>,
    thread: Obj,
    fast_until: Option<DateTime<Utc>>,
    /// The current read's [`ReadRequest::seq`].
    seq: u64,
    /// The server took `afterPosition: -1` once, so a later failure there is not an old server.
    minus_one_ok: bool,
    /// Fell back from `-1` to `0` (item 0 is not shown).
    fell_back: bool,
}

impl Follower {
    /// The machine the thread lives on changed (the environment list arrived or was relabelled):
    /// later rows and poll intervals use this one.
    pub fn set_env(&mut self, env: Env) {
        self.cfg.env = env;
    }

    /// The machine as configured.
    pub fn env(&self) -> &Env {
        &self.cfg.env
    }

    /// A follower that starts with an initial poll.
    pub fn new(cfg: Config) -> Follower {
        Follower {
            cfg,
            phase: Phase0::Probe,
            initial: true,
            cursor: -1,
            page_cursor: -1,
            open_min: None,
            printed: HashMap::new(),
            running: vec![],
            tail_items: vec![],
            last_state: None,
            last_run: None,
            last_status: None,
            thread: Obj::new(),
            fast_until: None,
            seq: 0,
            minus_one_ok: false,
            fell_back: false,
        }
    }

    /// Start over with an initial poll (header and all items again), keeping the last state, so
    /// no transition is reported for a state already known. Call
    /// [`Follower::start_poll`] next.
    pub fn reset(&mut self) {
        self.printed.clear();
        self.cursor = -1;
        self.phase = Phase0::Probe;
        self.initial = true;
        self.seq += 1;
    }

    /// Begin a poll: the next read starts where the last one may resume.
    pub fn start_poll(&mut self) -> ReadRequest {
        self.page_cursor = self.cursor;
        self.open_min = None;
        self.seq += 1;
        self.next_read()
    }

    /// The read to run next.
    pub fn next_read(&self) -> ReadRequest {
        let seq = self.seq;
        match self.phase {
            Phase0::Probe => ReadRequest { after_position: 0, limit: 1, seq },
            Phase0::Page => ReadRequest { after_position: self.page_cursor, limit: PAGE, seq },
        }
    }

    /// Feed the result of `req` (from [`Follower::next_read`] or [`Next::Read`]): `Ok` with the
    /// tool's JSON object, or why the call failed (the caller keeps the error to report it).
    pub fn on_read(&mut self, req: ReadRequest, res: Result<&Obj, ReadError>, now: DateTime<Utc>) -> Step {
        if req.seq != self.seq {
            return Step { events: vec![], next: Next::Stale };
        }
        self.seq += 1;
        match self.phase {
            Phase0::Probe => match res {
                Ok(d) => {
                    // forward reads only: older linked servers reject the "newest first" form
                    let count = d.get("thread").map(|t| t.i("itemCount")).unwrap_or(0);
                    self.cursor = (-1i64).max(count - self.cfg.history - 1);
                    self.page_cursor = self.cursor;
                    self.open_min = None;
                    self.phase = Phase0::Page;
                    Step { events: vec![], next: Next::Read(self.next_read()) }
                }
                Err(_) => {
                    self.initial = false;
                    Step { events: vec![], next: Next::Failed }
                }
            },
            Phase0::Page => match res {
                Ok(d) => {
                    self.minus_one_ok |= self.page_cursor < 0;
                    self.on_page(d, now)
                }
                Err(ReadError::Rejected) if self.page_cursor < 0 && !self.minus_one_ok => {
                    // -1 = from the very first item; older servers only take >= 0 (and lose item 0)
                    self.fell_back = true;
                    self.page_cursor = 0;
                    self.cursor = self.cursor.max(0);
                    Step { events: vec![], next: Next::Read(self.next_read()) }
                }
                Err(_) => {
                    self.initial = false;
                    Step { events: vec![], next: Next::Failed }
                }
            },
        }
    }

    fn on_page(&mut self, d: &Obj, now: DateTime<Utc>) -> Step {
        let mut ev = vec![];
        let items = d.arr("items");
        let more = d.b("hasMore");
        let mut t = norm(&obj(d.get("thread").cloned().unwrap_or(Value::Null)), &self.cfg.env);
        self.tail_items.extend(items.iter().cloned());
        let n = self.tail_items.len();
        if n > TAIL_ITEMS {
            self.tail_items.drain(..n - TAIL_ITEMS);
        }
        let initial = self.initial;
        if initial {
            ev.push(ThreadEvent::Header(Meta::of(&t)));
        }
        for it in &items {
            let iid = it.st("itemId").to_string();
            let seen = self.printed.get(&iid).copied();
            let ask = is_ask(it.st("type"));
            if !is_final(it) {
                let pos = it.i("position");
                self.open_min = Some(self.open_min.map_or(pos, |m| m.min(pos)));
                let what = it
                    .s("title")
                    .map(String::from)
                    .or_else(|| {
                        it.s("text").map(|t| t.split('\n').next().unwrap_or("").to_string()).filter(|s| !s.is_empty())
                    })
                    .unwrap_or_else(|| it.st("type").to_string());
                self.set_running(&iid, what);
                if ask && seen.is_none() {
                    self.printed.insert(iid, Printed::Ask);
                    ev.push(ThreadEvent::Item { item: it.clone(), phase: Phase::Ask });
                }
                continue;
            }
            self.running.retain(|(k, _)| k != &iid);
            if seen == Some(Printed::Final) {
                continue;
            }
            self.printed.insert(iid, Printed::Final);
            let phase = if ask && seen == Some(Printed::Ask) { Phase::AnsweredAsk } else { Phase::Final };
            ev.push(ThreadEvent::Item { item: it.clone(), phase });
        }
        let last = items.iter().map(|i| i.i("position")).fold(self.page_cursor, i64::max);
        // the next page goes on after the newest; the next poll re-reads unfinished items
        self.page_cursor = last;
        self.cursor = self.open_min.map(|p| p - 1).unwrap_or(last);
        if needs_tail(&t, now) {
            let tail = tail_state(&self.tail_items, t.s("latestRunId"));
            set_tail(&mut t, tail);
            set_state(&mut t);
        }
        // norm() always writes a known state; an unknown one (not reachable today) raises no
        // transition or status, as the old string comparisons matched nothing for it
        let parsed = State::parse(t.st("state"));
        if !matches!(parsed, Some(State::Running | State::Waiting)) {
            self.running.clear();
        }
        let Some(state) = parsed else {
            self.thread = t;
            self.initial = false;
            let next = if more { Next::Read(self.next_read()) } else { Next::Done };
            return Step { events: ev, next };
        };
        let run = t.s("latestRunId").map(String::from);
        if Some(state) != self.last_state || run != self.last_run {
            ev.push(ThreadEvent::Transition {
                old: self.last_state,
                new: state,
                prev_run_id: self.last_run.clone(),
                run_id: run.clone(),
                initial,
                thread: t.clone(),
            });
            self.last_state = Some(state);
            self.last_run = run;
        }
        let detail = if state == State::Running {
            self.running_label().map(|d| one_line(d, 80)).unwrap_or_default()
        } else {
            String::new()
        };
        let status = (state, detail.clone());
        if self.last_status.as_ref() != Some(&status) {
            self.last_status = Some(status);
            ev.push(ThreadEvent::State { state, detail, title: t.s("title").unwrap_or("untitled").to_string() });
        }
        self.thread = t;
        self.initial = false;
        if more {
            return Step { events: ev, next: Next::Read(self.next_read()) };
        }
        if state == State::Settled {
            ev.push(ThreadEvent::Settled);
        }
        Step { events: ev, next: Next::Done }
    }

    fn set_running(&mut self, id: &str, what: String) {
        match self.running.iter_mut().find(|(k, _)| k == id) {
            Some(e) => e.1 = what,
            None => self.running.push((id.to_string(), what)),
        }
    }

    /// What the newest open item is doing (its title, else its first text line, else its type).
    pub fn running_label(&self) -> Option<&str> {
        self.running.last().map(|(_, v)| v.as_str())
    }

    /// The last state seen, if any.
    pub fn state(&self) -> Option<State> {
        self.last_state
    }

    /// The last normalized thread row (empty before the first page).
    pub fn thread(&self) -> &Obj {
        &self.thread
    }

    /// `afterPosition` the next poll starts at.
    pub fn cursor(&self) -> i64 {
        self.cursor
    }

    /// Whether the server took `afterPosition: -1` (so it isn't an older one).
    pub fn minus_one_ok(&self) -> bool {
        self.minus_one_ok
    }

    /// Whether a read from `-1` failed and the follower went on from `0`, the old-server
    /// workaround (which skips item 0).
    pub fn fell_back(&self) -> bool {
        self.fell_back
    }

    /// Poll fast for a while (after the user sent something).
    pub fn bump(&mut self, now: DateTime<Utc>) {
        self.fast_until = Some(now + chrono::Duration::from_std(BUMP).unwrap_or_default());
    }

    /// How long to wait before the next poll: quick while the agent works or wants you (or right
    /// after a [`Follower::bump`]); idle chats, especially over the relay, check in less often.
    pub fn interval(&self, now: DateTime<Utc>) -> Duration {
        let base = if self.cfg.env.local { LOCAL_POLL } else { REMOTE_POLL };
        let fast = matches!(self.last_state, Some(State::Running | State::Waiting | State::NeedsYou));
        let bumped = self.fast_until.is_some_and(|u| now < u);
        Duration::from_secs_f64(if fast || bumped { base } else { base * IDLE_FACTOR })
    }
}

#[doc(hidden)]
pub mod check;

#[cfg(test)]
mod tests;

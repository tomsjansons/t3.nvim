//! The thread list: one poller per environment and the `list.sub` subscription.
//!
//! A fetch is the old board's `Shared::fetch`, as a chain of T3 calls:
//! 1. the machine's projects (every page), reused for `projects_ttl`;
//! 2. `t3_thread_list{allProjects}` (active threads only, unless some client lists all);
//! 3. on an older linked server (a version mismatch) the threads project by project, newest
//!    30 each, splitting a page that fails until the thread that breaks it is isolated and
//!    skipped (t3code-nvim-mcp's `T3ApiExt::thread_list`);
//! 4. for finished turns on older servers, the last items (`tail_state`), cached per
//!    `(env, thread, updatedAt)` and read in parallel on the poll lane;
//! 5. for running threads the listing gives no `pendingRequestCount` for (it never does today;
//!    only `t3_thread_read` has it), that count, cached per `(env, thread, updatedAt)`;
//! 6. rows get their project's title and root.
//!
//! After that, the worktrees of listed threads the hub doesn't know yet are read in the
//! background (`crate::cwds`).
//!
//! Then the lifecycle diff runs, every row feeds the signal engine, and list subscribers get
//! `threads` deltas: `{full}` once, then `{upsert, remove}` by row hash. `envs` goes out when
//! any machine's status changes. This machine is polled every `local_every`, linked ones every
//! `remote_every`; one fetch per machine at a time.
use crate::calls::{list_env_arg, Call, EnvStep, Reply, TIMEOUT};
use crate::io::{ErrorInfo, Lane};
use crate::life::Coverage;
use crate::{dur, ClientId, Hub};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{json, Value};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use t3code_nvim_model::children::{busy_parents, roll_up};
use t3code_nvim_model::{
    needs_pending, needs_tail, norm, obj, set_state, set_tail, tail_state, Env, Get, Obj, State, ThreadKey,
};
use t3code_nvim_proto::event::{EnvStatus, Envs, Threads, ThreadsDelta};
use t3code_nvim_proto::Event;

/// Newest threads per project on an older linked server (t3code-nvim-mcp's `LEGACY_PER_PROJECT`).
pub(crate) const LEGACY_PER_PROJECT: i64 = 30;

/// A client's list subscription: whether it lists settled threads too, and the hash of each
/// row it has.
#[derive(Clone, Debug, Default)]
pub(crate) struct ListView {
    pub all: bool,
    pub sent: HashMap<ThreadKey, u64>,
}

/// One fetch in progress.
#[derive(Debug)]
pub(crate) struct Job {
    id: u64,
    /// Settled threads included.
    all: bool,
    /// Projects read in this fetch (`None`: the cached ones are used).
    projects: Option<Vec<Obj>>,
    rows: Vec<Obj>,
    legacy: bool,
    skipped: u64,
    /// Older server: pages still to read, `(project, cursor, n)`, next one last.
    stack: Vec<(String, i64, i64)>,
    /// Tail and pending-count reads still out.
    tails: usize,
}

/// One environment's poller.
#[derive(Debug)]
pub(crate) struct EnvPoll {
    pub env: Env,
    pub rows: Vec<Obj>,
    pub projects: Vec<Obj>,
    projects_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
    pub skipped: u64,
    pub legacy: bool,
    job: Option<Job>,
    next_at: DateTime<Utc>,
    /// Fetch again as soon as the current fetch ends.
    refetch: bool,
    /// The last listing included settled threads.
    listed_all: bool,
    /// A fetch has finished (or failed) at least once.
    loaded: bool,
}

impl EnvPoll {
    fn new(env: Env, now: DateTime<Utc>) -> EnvPoll {
        EnvPoll {
            env,
            rows: vec![],
            projects: vec![],
            projects_at: None,
            error: None,
            skipped: 0,
            legacy: false,
            job: None,
            next_at: now,
            refetch: false,
            listed_all: false,
            loaded: false,
        }
    }

    fn status(&self) -> EnvStatus {
        EnvStatus {
            id: self.env.id.clone(),
            label: self.env.label.clone(),
            local: self.env.local,
            error: self.error.clone(),
            skipped: self.skipped,
            legacy: self.legacy,
            loading: !self.loaded && self.error.is_none(),
        }
    }
}

fn row_hash(r: &Obj) -> u64 {
    let mut h = DefaultHasher::new();
    serde_json::to_string(r).unwrap_or_default().hash(&mut h);
    h.finish()
}

impl<Tz: TimeZone> Hub<Tz> {
    pub(crate) fn envs_loaded(&mut self, envs: Vec<Env>) {
        let now = self.now;
        let mut old: HashMap<String, EnvPoll> = self.envs.drain(..).map(|e| (e.env.id.clone(), e)).collect();
        self.envs = envs
            .into_iter()
            .map(|e| match old.remove(&e.id) {
                Some(mut p) => {
                    p.env = e;
                    p
                }
                None => EnvPoll::new(e, now),
            })
            .collect();
        for gone in old.into_keys() {
            self.life.known.remove(&gone);
            self.background_follow_drop(&gone);
        }
        self.envs_ready = true;
        self.envs_error = None;
        // followers opened before (or across) a relabel read their machine afresh
        let keys: Vec<ThreadKey> = self.follows.keys().cloned().collect();
        for k in keys {
            let env = self.env_of(k.env());
            self.follow_env(&k, env);
        }
        self.unpark();
        self.env_tick();
        self.list_broadcast();
        self.envs_broadcast();
    }

    fn env_mut(&mut self, id: &str) -> Option<&mut EnvPoll> {
        self.envs.iter_mut().find(|e| e.env.id == id)
    }

    /// Start the fetches that are due.
    pub(crate) fn env_tick(&mut self) {
        let now = self.now;
        let due: Vec<String> =
            self.envs.iter().filter(|e| e.job.is_none() && e.next_at <= now).map(|e| e.env.id.clone()).collect();
        for id in due {
            self.start_fetch(&id);
        }
    }

    /// The earliest due fetch.
    pub(crate) fn env_deadline(&self) -> Option<DateTime<Utc>> {
        self.envs.iter().filter(|e| e.job.is_none()).map(|e| e.next_at).min()
    }

    /// Fetch `env` now, or right after the fetch in progress.
    pub(crate) fn refetch(&mut self, id: &str) {
        let now = self.now;
        let Some(e) = self.env_mut(id) else { return };
        if e.job.is_some() {
            e.refetch = true;
        } else {
            e.next_at = now;
            self.start_fetch(id);
        }
    }

    fn wants_all(&self) -> bool {
        self.clients.values().any(|c| c.list.as_ref().is_some_and(|l| l.all))
    }

    fn start_fetch(&mut self, id: &str) {
        let now = self.now;
        let all = self.wants_all();
        let ttl = dur(self.cfg.projects_ttl);
        let job_id = self.corr();
        let Some(e) = self.env_mut(id) else { return };
        let stale = e.projects.is_empty() || e.projects_at.is_none_or(|t| now - t > ttl);
        e.job = Some(Job {
            id: job_id,
            all,
            projects: stale.then(Vec::new),
            rows: vec![],
            legacy: false,
            skipped: 0,
            stack: vec![],
            tails: 0,
        });
        if stale {
            self.projects_page(id, job_id, Value::from(0));
        } else {
            self.thread_list(id, job_id);
        }
    }

    fn projects_page(&mut self, id: &str, job: u64, cursor: Value) {
        let env = self.env_of(id);
        let args = json!({"environmentId": list_env_arg(&env), "cursor": cursor, "limit": 100});
        self.call_t3(
            id,
            "t3_project_list",
            args,
            TIMEOUT,
            Lane::Poll,
            Call::Env { env: id.into(), job, step: EnvStep::Projects },
        );
    }

    fn thread_list(&mut self, id: &str, job: u64) {
        let env = self.env_of(id);
        let all = self.env_mut(id).and_then(|e| e.job.as_ref()).map(|j| j.all).unwrap_or(false);
        let settled = if all { Value::Null } else { Value::from(false) };
        let args = json!({"environmentId": list_env_arg(&env), "allProjects": true, "settled": settled, "limit": self.cfg.list_limit});
        self.call_t3(
            id,
            "t3_thread_list",
            args,
            TIMEOUT,
            Lane::Poll,
            Call::Env { env: id.into(), job, step: EnvStep::List },
        );
    }

    pub(crate) fn env_result(&mut self, id: &str, job: u64, step: EnvStep, result: Result<Obj, ErrorInfo>) {
        let Some(e) = self.env_mut(id) else { return };
        let Some(j) = e.job.as_mut().filter(|j| j.id == job) else { return };
        match (step, result) {
            (EnvStep::Projects, Ok(d)) => {
                let ps = j.projects.get_or_insert_with(Vec::new);
                ps.extend(d.arr("projects").into_iter().map(obj));
                let cursor = d.get("nextCursor").cloned().unwrap_or(Value::Null);
                if cursor.is_null() {
                    ps.retain(|p| !p.b("archivedAt") && !p.b("deletedAt"));
                    self.thread_list(id, job);
                } else {
                    self.projects_page(id, job, cursor);
                }
            }
            (EnvStep::List, Ok(d)) => {
                j.rows = d.arr("threads").into_iter().map(obj).collect();
                self.after_rows(id);
            }
            (EnvStep::List, Err(err)) if err.mismatch => {
                // an older linked server: project by project
                j.legacy = true;
                let projects = j.projects.clone().unwrap_or_else(|| e.projects.clone());
                let j = e.job.as_mut().expect("checked");
                j.stack = projects.iter().rev().map(|p| (p.st("id").to_string(), 0, LEGACY_PER_PROJECT)).collect();
                self.next_legacy(id);
            }
            (EnvStep::Legacy { .. }, Ok(d)) => {
                j.stack.pop();
                j.rows.extend(d.arr("threads").into_iter().map(obj));
                self.next_legacy(id);
            }
            (EnvStep::Legacy { n }, Err(err)) => {
                let (pid, cursor) = match j.stack.pop() {
                    Some(top) => (top.0, top.1),
                    None => return self.fetch_failed(id, err),
                };
                if n == 1 {
                    j.skipped += 1; // unreadable through the link until that machine runs `t3 update`
                } else if !err.mismatch {
                    return self.fetch_failed(id, err);
                } else {
                    let h = n / 2;
                    j.stack.push((pid.clone(), cursor + h, n - h));
                    j.stack.push((pid, cursor, h));
                }
                self.next_legacy(id);
            }
            (EnvStep::Tail { idx }, res) => {
                let at = j.rows.get(idx).map(|r| r.st("updatedAt").to_string());
                if let (Ok(d), Some(at)) = (&res, &at) {
                    self.remember_cwd(id, d, Some(at));
                }
                let Some(j) = self.env_mut(id).and_then(|e| e.job.as_mut()) else { return };
                let run = j.rows.get(idx).and_then(|r| r.s("latestRunId").map(String::from));
                // a failed read reads as no tail, cached like one (as the board did)
                let tail = res.ok().and_then(|d| tail_state(&d.arr("items"), run.as_deref()));
                let Some(r) = j.rows.get_mut(idx) else { return };
                set_tail(r, tail);
                let key = (id.to_string(), r.st("threadId").to_string(), r.st("updatedAt").to_string());
                j.tails = j.tails.saturating_sub(1);
                let done = j.tails == 0;
                self.tails.insert(key, tail);
                if done {
                    self.finish_fetch(id);
                }
            }
            (EnvStep::Pending { idx }, res) => {
                // a failed read counts no questions this time and isn't cached (the next poll
                // reads again)
                let at = j.rows.get(idx).map(|r| r.st("updatedAt").to_string());
                if let (Ok(d), Some(at)) = (&res, &at) {
                    self.remember_cwd(id, d, Some(at));
                }
                let Some(j) = self.env_mut(id).and_then(|e| e.job.as_mut()) else { return };
                let n = res
                    .ok()
                    .and_then(|d| d.get("thread").and_then(|t| t.get("pendingRequestCount")).and_then(Value::as_i64));
                let Some(r) = j.rows.get_mut(idx) else { return };
                r.insert("pendingRequestCount".into(), n.unwrap_or(0).into());
                let key = (id.to_string(), r.st("threadId").to_string(), r.st("updatedAt").to_string());
                j.tails = j.tails.saturating_sub(1);
                let done = j.tails == 0;
                if let Some(n) = n {
                    self.pending.insert(key, n);
                }
                if done {
                    self.finish_fetch(id);
                }
            }
            (_, Err(err)) => self.fetch_failed(id, err),
        }
    }

    /// The next legacy page; the rows when there are none left.
    fn next_legacy(&mut self, id: &str) {
        let env = self.env_of(id);
        let limit = self.cfg.list_limit;
        let Some(j) = self.env_mut(id).and_then(|e| e.job.as_mut()) else { return };
        let job = j.id;
        let settled = if j.all { Value::Null } else { Value::from(false) };
        match j.stack.last().cloned() {
            Some((pid, cursor, n)) => {
                let args = json!({"environmentId": list_env_arg(&env), "projectId": pid, "settled": settled,
                                  "includeSubagents": false, "limit": n, "cursor": cursor});
                // the page stays on the stack until it is answered (its error handling needs it)
                let call = Call::Env { env: id.into(), job, step: EnvStep::Legacy { n } };
                self.call_t3(id, "t3_thread_list", args, TIMEOUT, Lane::Poll, call);
            }
            None => {
                j.rows.sort_by(|a, b| b.st("updatedAt").cmp(a.st("updatedAt")));
                j.rows.truncate(limit.max(0) as usize);
                self.after_rows(id);
            }
        }
    }

    /// Rows are in: normalize them and read the tails they need.
    fn after_rows(&mut self, id: &str) {
        let now = self.now;
        let Some(idx) = self.envs.iter().position(|e| e.env.id == id) else { return };
        let env = self.envs[idx].env.clone();
        let mut todo = vec![];
        let mut pending_todo = vec![];
        {
            let (tails, pending) = (&self.tails, &self.pending);
            let Some(j) = self.envs[idx].job.as_mut() else { return };
            j.rows = j.rows.iter().map(|t| norm(t, &env)).collect();
            for (i, r) in j.rows.iter_mut().enumerate() {
                if needs_pending(r) {
                    let key = (env.id.clone(), r.st("threadId").to_string(), r.st("updatedAt").to_string());
                    match pending.get(&key) {
                        Some(n) => {
                            r.insert("pendingRequestCount".into(), (*n).into());
                        }
                        None => pending_todo.push((i, r.st("threadId").to_string())),
                    }
                }
                if !needs_tail(r, now) {
                    continue;
                }
                let key = (env.id.clone(), r.st("threadId").to_string(), r.st("updatedAt").to_string());
                match tails.get(&key) {
                    Some(t) => set_tail(r, *t),
                    None => todo.push((i, r.st("threadId").to_string(), r.i("itemCount"))),
                }
            }
            j.tails = todo.len() + pending_todo.len();
        }
        if todo.is_empty() && pending_todo.is_empty() {
            return self.finish_fetch(id);
        }
        let job = self.envs[idx].job.as_ref().map(|j| j.id).unwrap_or(0);
        for (i, tid, count) in todo {
            let args = json!({"environmentId": list_env_arg(&env), "threadId": tid, "view": "activity",
                              "afterPosition": (count - 25).max(0), "limit": 25, "maxCharsPerItem": 400});
            self.call_t3(
                id,
                "t3_thread_read",
                args,
                TIMEOUT,
                Lane::Poll,
                Call::Env { env: id.into(), job, step: EnvStep::Tail { idx: i } },
            );
        }
        for (i, tid) in pending_todo {
            // only the thread header is wanted; one short item is the least a read returns
            let args = json!({"environmentId": list_env_arg(&env), "threadId": tid, "view": "activity",
                              "limit": 1, "maxCharsPerItem": 1});
            self.call_t3(
                id,
                "t3_thread_read",
                args,
                TIMEOUT,
                Lane::Poll,
                Call::Env { env: id.into(), job, step: EnvStep::Pending { idx: i } },
            );
        }
    }

    fn finish_fetch(&mut self, id: &str) {
        let now = self.now;
        let limit = self.cfg.list_limit;
        let every = dur(if self.env_of(id).local { self.cfg.local_every } else { self.cfg.remote_every });
        let Some(e) = self.env_mut(id) else { return };
        let Some(mut j) = e.job.take() else { return };
        if let Some(p) = j.projects.take() {
            e.projects = p;
            e.projects_at = Some(now);
        }
        for r in j.rows.iter_mut() {
            set_state(r);
            let p = e.projects.iter().find(|p| p.s("id").is_some() && p.s("id") == r.s("projectId"));
            r.insert("project".into(), p.and_then(|p| p.s("title")).unwrap_or("").into());
            r.insert("project_root".into(), p.and_then(|p| p.get("workspaceRoot").cloned()).unwrap_or(Value::Null));
        }
        e.rows = std::mem::take(&mut j.rows);
        e.error = None;
        e.legacy = j.legacy;
        e.skipped = j.skipped;
        e.listed_all = j.all;
        e.loaded = true;
        e.next_at = if std::mem::take(&mut e.refetch) { now } else { now + every };
        let coverage = if j.skipped > 0 {
            Coverage::Partial
        } else if j.all && !j.legacy && (e.rows.len() as i64) < limit {
            Coverage::Exhaustive
        } else {
            Coverage::Filtered
        };
        let others = self.roll_up_children(id);
        let rows = self.env_mut(id).map(|e| e.rows.clone()).unwrap_or_default();
        // the tail cache keeps only what this listing still has
        let keep: std::collections::HashSet<(String, String, String)> = rows
            .iter()
            .map(|r| (id.to_string(), r.st("threadId").to_string(), r.st("updatedAt").to_string()))
            .collect();
        self.tails.retain(|k, _| k.0 != id || keep.contains(k));
        self.pending.retain(|k, _| k.0 != id || keep.contains(k));
        self.lifecycle_listing(id, &rows, coverage, j.all);
        for r in rows.iter().chain(&others) {
            if let Ok(k) = ThreadKey::of(r) {
                self.observe_row(&k, r);
            }
        }
        self.background_follow(id);
        self.list_broadcast();
        self.envs_broadcast();
        self.fill_cwds(id);
        self.env_tick();
    }

    /// Recompute [`Hub::busy_parents`] from every machine's rows and roll each row's state up
    /// with it (`t3code_nvim_model::children`). Returns the rows of other machines than `id`
    /// whose state changed (a child here started or ended for a parent there), and refreshes
    /// the state the chat shows for followed threads whose children started or ended.
    fn roll_up_children(&mut self, id: &str) -> Vec<Obj> {
        let before: HashMap<(String, String), String> = self
            .envs
            .iter()
            .flat_map(|e| {
                e.rows
                    .iter()
                    .map(move |r| ((e.env.id.clone(), r.st("threadId").to_string()), r.st("state").to_string()))
            })
            .collect();
        for r in self.envs.iter_mut().flat_map(|e| e.rows.iter_mut()) {
            set_state(r);
        }
        let busy = busy_parents(self.envs.iter().flat_map(|e| e.rows.iter()));
        let mut others = vec![];
        for e in self.envs.iter_mut() {
            for r in e.rows.iter_mut() {
                let at = (e.env.id.clone(), r.st("threadId").to_string());
                let own = State::parse(r.st("state")).unwrap_or(State::Idle);
                let state = roll_up(own, busy.contains(&at));
                r.insert("state".into(), state.as_str().into());
                if e.env.id != id && before.get(&at).map(String::as_str) != Some(state.as_str()) {
                    others.push(r.clone());
                }
            }
        }
        let flipped: Vec<ThreadKey> = busy
            .symmetric_difference(&self.busy_parents)
            .filter_map(|(env, tid)| ThreadKey::new(env, tid).ok())
            .collect();
        self.busy_parents = busy;
        for key in flipped {
            self.follow_state_again(&key);
        }
        others
    }

    /// Whether a child of the thread is busy.
    pub(crate) fn child_busy(&self, key: &ThreadKey) -> bool {
        self.busy_parents.contains(&(key.env().to_string(), key.thread().to_string()))
    }

    fn fetch_failed(&mut self, id: &str, err: ErrorInfo) {
        let now = self.now;
        let every = dur(if self.env_of(id).local { self.cfg.local_every } else { self.cfg.remote_every });
        let Some(e) = self.env_mut(id) else { return };
        e.job = None;
        e.error = Some(err.message);
        e.loaded = true;
        e.next_at = if std::mem::take(&mut e.refetch) { now } else { now + every };
        self.envs_broadcast();
    }

    /// Every environment's status.
    pub(crate) fn env_statuses(&self) -> Vec<EnvStatus> {
        self.envs.iter().map(|e| e.status()).collect()
    }

    /// The rows a list client sees, in list order.
    fn visible_rows(&self, all: bool) -> Vec<Obj> {
        let rows: Vec<Obj> = self.envs.iter().flat_map(|e| e.rows.iter().cloned()).collect();
        t3code_nvim_model::list::visible(rows, all, self.now)
    }

    /// `list.sub`: the rows in full, then deltas. From a client that is already subscribed it is
    /// also a refetch (the list's `R`): every machine is read again now.
    pub(crate) fn list_sub(&mut self, reply: Reply, all: bool) {
        let client = reply.client;
        let rows = self.visible_rows(all);
        let sent = rows.iter().filter_map(|r| Some((ThreadKey::of(r).ok()?, row_hash(r)))).collect();
        let Some(c) = self.clients.get_mut(&client) else { return };
        let again = c.list.is_some();
        c.list = Some(ListView { all, sent });
        self.reply_ok(&reply, crate::io::empty());
        if self.notify(client, Event::Threads(Threads::Full { full: rows })) {
            let envs = self.env_statuses();
            self.notify(client, Event::Envs(Envs { envs }));
        }
        if again || all {
            let ids: Vec<String> =
                self.envs.iter().filter(|e| again || !e.listed_all).map(|e| e.env.id.clone()).collect();
            for id in ids {
                self.refetch(&id);
            }
        }
    }

    pub(crate) fn list_unsub(&mut self, reply: Reply) {
        if let Some(c) = self.clients.get_mut(&reply.client) {
            c.list = None;
        }
        self.reply_ok(&reply, crate::io::empty());
    }

    /// Send each list client what changed for it.
    pub(crate) fn list_broadcast(&mut self) {
        let subs: Vec<(ClientId, bool)> =
            self.clients.iter().filter_map(|(id, c)| c.list.as_ref().map(|l| (*id, l.all))).collect();
        let mut cache: [Option<Vec<Obj>>; 2] = [None, None];
        for (client, all) in subs {
            let rows = cache[all as usize].get_or_insert_with(|| self.visible_rows(all)).clone();
            let Some(view) = self.clients.get_mut(&client).and_then(|c| c.list.as_mut()) else { continue };
            let mut now_sent = HashMap::new();
            let mut upsert = vec![];
            for r in rows {
                let Ok(k) = ThreadKey::of(&r) else { continue };
                let h = row_hash(&r);
                if view.sent.get(&k) != Some(&h) {
                    upsert.push(r);
                }
                now_sent.insert(k, h);
            }
            let mut remove: Vec<ThreadKey> = view.sent.keys().filter(|k| !now_sent.contains_key(*k)).cloned().collect();
            remove.sort();
            view.sent = now_sent;
            if !upsert.is_empty() || !remove.is_empty() {
                self.notify(client, Event::Threads(Threads::Delta(ThreadsDelta { upsert, remove })));
            }
        }
    }

    /// Send `envs` to list clients when any machine's status changed.
    pub(crate) fn envs_broadcast(&mut self) {
        let now = self.env_statuses();
        if self.last_envs.as_ref() == Some(&now) {
            return;
        }
        self.last_envs = Some(now.clone());
        let subs: Vec<ClientId> = self.clients.iter().filter(|(_, c)| c.list.is_some()).map(|(id, _)| *id).collect();
        for c in subs {
            self.notify(c, Event::Envs(Envs { envs: now.clone() }));
        }
    }
}

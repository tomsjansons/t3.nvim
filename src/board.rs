//! `t3z board`: the T3 sidebar across all machines, kept in step with the chat stack on the right.
use crate::api::*;
use crate::util::*;
use crate::tui::*;
use crate::zellij::*;
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone)]
pub struct BoardArgs {
    pub auto: bool,
    pub recent_hours: f64,
    pub layout: String, // split | tabs | here
    pub view: String,   // nvim | plain
    pub local_every: f64,
    pub remote_every: f64,
}

#[derive(Default, Clone)]
struct EnvData {
    threads: Vec<Obj>,
    projects: Vec<Obj>,
    projects_at: f64,
    error: Option<String>,
    skipped: i64,
}

type TailKey = (String, String, String);

/// What the background fetchers and the UI share.
pub struct Shared {
    envs: Vec<Env>,
    data: Mutex<HashMap<String, EnvData>>,
    tails: Mutex<HashMap<TailKey, Option<&'static str>>>, // (env, thread, updatedAt) -> waiting | limited
    show_all: AtomicBool,
    stop: AtomicBool,
    peekers: Mutex<HashMap<String, Arc<Vec<T3>>>>, // env -> T3 clients for parallel tail reads
}

impl Shared {
    pub fn new(envs: Vec<Env>) -> Arc<Shared> {
        Arc::new(Shared {
            envs,
            data: Mutex::new(HashMap::new()),
            tails: Mutex::new(HashMap::new()),
            show_all: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            peekers: Mutex::new(HashMap::new()),
        })
    }

    fn fetch(&self, api: &T3, env: &Env) {
        let eid = if env.local { None } else { Some(env.id.as_str()) };
        let res: R<()> = (|| {
            let prev = self.data.lock().unwrap().get(&env.id).cloned().unwrap_or_default();
            let (projects, pat) = if prev.projects.is_empty() || now_f() - prev.projects_at > 120.0 {
                (api.projects(eid)?, now_f())
            } else {
                (prev.projects, prev.projects_at)
            };
            let pids: Vec<String> = projects.iter().map(|p| p.st("id").to_string()).collect();
            let settled = if self.show_all.load(Ordering::SeqCst) { None } else { Some(false) };
            let threads = api.threads(eid, settled, 100, Some(pids))?;
            let mut rows: Vec<Obj> = threads.iter().map(|t| norm(t, env)).collect();
            self.add_tails(env, &mut rows);
            for r in rows.iter_mut() {
                let p = projects.iter().find(|p| p.s("id").is_some() && p.s("id") == r.s("projectId"));
                r.insert("project".into(), p.and_then(|p| p.s("title")).unwrap_or("").into());
                r.insert("project_root".into(), p.and_then(|p| p.get("workspaceRoot").cloned()).unwrap_or(Value::Null));
            }
            let skipped = eid.and_then(|e| api.skipped.lock().unwrap().get(e).copied()).unwrap_or(0);
            self.data.lock().unwrap().insert(
                env.id.clone(),
                EnvData { threads: rows, projects, projects_at: pat, error: None, skipped },
            );
            Ok(())
        })();
        if let Err(e) = res {
            let mut data = self.data.lock().unwrap();
            data.entry(env.id.clone()).or_default().error = Some(e.msg().to_string());
        }
    }

    /// Waiting / limited for threads on older servers, cached until the thread changes.
    pub fn add_tails(&self, env: &Env, rows: &mut [Obj]) {
        let mut todo = vec![];
        {
            let tails = self.tails.lock().unwrap();
            for (i, r) in rows.iter_mut().enumerate() {
                if !needs_tail(r) {
                    continue;
                }
                let key = (env.id.clone(), r.st("threadId").to_string(), r.st("updatedAt").to_string());
                match tails.get(&key) {
                    Some(t) => set_tail(r, *t),
                    None => todo.push((key, i)),
                }
            }
        }
        if !todo.is_empty() {
            self.peek_tails(env, rows, todo);
        }
        for r in rows.iter_mut() {
            set_state(r);
        }
    }

    fn peek_tails(&self, env: &Env, rows: &mut [Obj], todo: Vec<(TailKey, usize)>) {
        let pool = {
            let mut p = self.peekers.lock().unwrap();
            match p.get(&env.id) {
                Some(pool) => pool.clone(),
                None => {
                    let pool: Vec<T3> = (0..4).filter_map(|_| T3::new().ok()).collect();
                    if pool.is_empty() {
                        return;
                    }
                    let pool = Arc::new(pool);
                    p.insert(env.id.clone(), pool.clone());
                    pool
                }
            }
        };
        let eid = if env.local { None } else { Some(env.id.clone()) };
        let jobs: Vec<(TailKey, usize, String, i64, Option<String>)> = todo
            .into_iter()
            .map(|(k, i)| {
                let r = &rows[i];
                (k, i, r.st("threadId").to_string(), r.i("itemCount"), r.s("latestRunId").map(String::from))
            })
            .collect();
        let n = pool.len();
        let results: Vec<(TailKey, usize, Option<&'static str>)> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..n)
                .map(|k| {
                    let (pool, jobs, eid) = (&pool, &jobs, &eid);
                    s.spawn(move || {
                        let mut out = vec![];
                        for (j, (key, i, tid, count, run)) in jobs.iter().enumerate() {
                            if j % n != k {
                                continue;
                            }
                            let tail = pool[k]
                                .call(
                                    "t3_thread_read",
                                    json!({"environmentId": eid, "threadId": tid, "view": "activity",
                                           "afterPosition": (count - 25).max(0), "limit": 25, "maxCharsPerItem": 400}),
                                )
                                .ok()
                                .and_then(|d| tail_state(&d.arr("items"), run.as_deref()));
                            out.push((key.clone(), *i, tail));
                        }
                        out
                    })
                })
                .collect();
            handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
        });
        let mut tails = self.tails.lock().unwrap();
        for (key, i, tail) in results {
            set_tail(&mut rows[i], tail);
            tails.insert(key, tail);
        }
    }

    fn all_threads(&self) -> Vec<Obj> {
        let data = self.data.lock().unwrap();
        // in machine order, so the board is stable
        self.envs.iter().filter_map(|e| data.get(&e.id)).flat_map(|d| d.threads.iter().cloned()).collect()
    }
}

// ── the selection file: what the placeholder pane shows ───────────────────
pub fn selection_file() -> PathBuf {
    let run = std::env::var("XDG_RUNTIME_DIR").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/tmp".into());
    let sess = std::env::var("ZELLIJ_SESSION_NAME").unwrap_or_else(|_| "none".into());
    PathBuf::from(run).join(format!("t3z-{}-{sess}.json", unsafe { libc::getuid() }))
}

fn write_selection(t: Option<&Obj>) {
    let keep = ["title", "state", "env_label", "env_local", "project", "updatedAt", "model"];
    let v = match t {
        Some(t) => Value::Object(keep.iter().map(|k| (k.to_string(), t.get(*k).cloned().unwrap_or(Value::Null))).collect()),
        None => json!({}),
    };
    let _ = std::fs::write(selection_file(), v.to_string());
}

fn str_id(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    }
}

pub struct Board {
    args: BoardArgs,
    sh: Arc<Shared>,
    api: T3,        // local calls, from the UI loop
    remote_api: T3, // slow relay calls (new threads on linked machines)
    sel: usize,
    top: usize,
    rows: Vec<Obj>,
    dismissed: HashMap<String, Option<String>>,
    opened: HashMap<String, Option<String>>,
    msg: String,
    size: Option<(usize, usize)>,
    shown: Option<String>, // what the right side shows: a thread tag or "placeholder"
    quiet_until: f64,
    prev_states: HashMap<String, String>,
    me: Option<String>,
}

impl Board {
    pub fn new(args: BoardArgs) -> R<Board> {
        let api = T3::new()?;
        let (_local, envs) = api.environments()?;
        Ok(Board {
            args,
            sh: Shared::new(envs),
            api,
            remote_api: T3::new()?,
            sel: 0,
            top: 0,
            rows: vec![],
            dismissed: HashMap::new(),
            opened: HashMap::new(),
            msg: String::new(),
            size: None,
            shown: None,
            quiet_until: 0.0,
            prev_states: HashMap::new(),
            me: std::env::var("ZELLIJ_PANE_ID").ok().filter(|s| !s.is_empty()),
        })
    }

    fn visible(&self, threads: Vec<Obj>) -> Vec<Obj> {
        let now = Utc::now();
        let show_all = self.sh.show_all.load(Ordering::SeqCst);
        let mut out: Vec<Obj> = threads
            .into_iter()
            .filter(|t| {
                if t.st("relationshipToParent") == "subagent" && !show_all {
                    return false;
                }
                let state = t.st("state");
                if let Some(snooze) = parse_iso(t.s("snoozedUntil")) {
                    if snooze > now && state != "needs_you" && state != "running" && !show_all {
                        return false;
                    }
                }
                !(state == "settled" && !show_all)
            })
            .collect();
        let key = |t: &Obj| (state_order(t.st("state")), -(parse_iso(t.s("updatedAt")).unwrap_or(now).timestamp_millis()));
        out.sort_by_key(key);
        out
    }

    // ── panes ──────────────────────────────────────────────────────────────
    fn wants_pane(&self, t: &Obj) -> bool {
        let state = t.st("state");
        if t.st("relationshipToParent") == "subagent" || state == "settled" {
            return false;
        }
        if ["running", "waiting", "needs_you", "limited"].contains(&state) {
            return true;
        }
        if state == "idle" {
            return false; // nothing to look at yet; Enter on the board still opens it
        }
        parse_iso(t.s("updatedAt"))
            .map(|d| (Utc::now() - d).num_milliseconds() as f64 / 3.6e6 < self.args.recent_hours)
            .unwrap_or(false)
    }

    fn sync(&mut self, threads: &[Obj]) {
        if zj(&["action", "list-clients"]).lines().count() < 2 {
            return; // no client attached: the session has no size yet
        }
        let panes = thread_panes();
        for t in threads {
            let key = t.st("tag").to_string();
            let run = t.s("latestRunId").map(String::from);
            if panes.contains_key(&key) {
                self.opened.insert(key, run);
                continue;
            }
            if let Some(r) = self.opened.remove(&key) {
                self.dismissed.insert(key.clone(), r); // we opened it and it's gone: the user closed it
            }
            if self.dismissed.get(&key).cloned().unwrap_or(None) == run {
                continue; // stay closed until a new turn starts
            }
            if self.args.auto && self.wants_pane(t) {
                self.open_pane(t, false);
            }
        }
    }

    fn my_pane(&self, panes: &[Value]) -> Option<Value> {
        let me = self.me.as_deref()?;
        panes.iter().find(|p| !p.b("is_plugin") && pane_id(p) == me).cloned()
    }

    fn chat_stack(&self) -> (Option<String>, Option<String>) {
        let panes = list_panes();
        let Some(me) = self.my_pane(&panes) else { return (None, None) };
        let tab = me.get("tab_id").cloned();
        for p in &panes {
            if p.b("is_plugin") || p.get("tab_id") != tab.as_ref() || pane_id(p) == pane_id(&me) {
                continue;
            }
            if p.b("is_floating") || p.b("exited") {
                continue;
            }
            let title = p.st("title");
            if tag_re().is_match(title) || title.starts_with(CHATS_PLACEHOLDER) {
                return (Some(str_id(tab.as_ref())), Some(format!("terminal_{}", pane_id(p))));
            }
        }
        (Some(str_id(tab.as_ref())), None)
    }

    fn project_tab(&self, name: &str, cwd: &str) -> Option<String> {
        let find = || {
            zj_json(&["action", "list-tabs", "-j"])
                .into_iter()
                .find(|tb| tb.st("name") == name)
                .map(|tb| str_id(tb.get("tab_id")))
        };
        if find().is_none() {
            zj(&[
                "action", "new-tab", "--name", name, "--cwd", cwd, "--no-focus", "--layout-string",
                "layout {\n pane size=1 borderless=true { plugin location=\"tab-bar\"; }\n pane name=\"shell\"\n pane size=1 borderless=true { plugin location=\"status-bar\"; }\n}",
            ]);
        }
        find()
    }

    fn open_pane(&mut self, t: &Obj, focus: bool) {
        let wt = t.s("worktreePath").or(t.s("project_root")).unwrap_or("");
        let cwd = if t.b("env_local") && !wt.is_empty() && Path::new(wt).is_dir() {
            wt.to_string()
        } else {
            home().to_string_lossy().into_owned()
        };
        let mut cmd: Vec<String> =
            ["run", "--name", &pane_name(t), "--cwd", &cwd, "--close-on-exit", "--no-focus"].iter().map(|s| s.to_string()).collect();
        let mut anchor = None;
        if self.args.layout == "tabs" {
            let name = format!(
                "{}{}",
                t.s("project").unwrap_or("T3"),
                if t.b("env_local") { String::new() } else { format!(" @{}", t.st("env_label")) }
            );
            if let Some(tab) = self.project_tab(&name, &cwd) {
                cmd.extend(["--tab-id".into(), tab, "--stacked".into()]);
            }
        } else if self.args.layout == "split" {
            let (tab, a) = self.chat_stack();
            if let Some(tab) = tab {
                cmd.extend(["--tab-id".into(), tab]);
            }
            anchor = a;
        }
        let keep = t.st("state") == "settled"; // opened on purpose: don't auto-close
        let (tid, env) = (t.st("threadId"), t.st("env"));
        if self.args.view == "nvim" {
            let q = |s: &str| serde_json::to_string(s).unwrap();
            let call = format!(
                "require('t3').open({{ thread = {}, env = {}, keep = {keep}, dedicated = true }})",
                q(tid),
                q(env)
            );
            cmd.extend(["--".into(), "nvim".into(), "--cmd".into(), format!("set rtp^={}", nvim_rtp()), "-c".into(), format!("lua {call}")]);
        } else {
            cmd.extend(["--".into(), self_exe(), "watch".into(), tid.into(), "--env".into(), env.into()]);
            if keep {
                cmd.push("--keep".into());
            }
        }
        let new_id = zj(&cmd);
        if let (Some(a), false) = (&anchor, new_id.is_empty()) {
            zj(&["action", "stack-panes", "--", a, &new_id]); // join the chat column on the right
        }
        if !new_id.is_empty() && focus {
            zj(&["action", "focus-pane-id", &new_id]);
        } else if !new_id.is_empty() {
            if let Some(me) = &self.me {
                zj(&["action", "focus-pane-id", &format!("terminal_{me}")]);
            }
        }
        let tag = t.st("tag").to_string();
        self.opened.insert(tag.clone(), t.s("latestRunId").map(String::from));
        self.dismissed.remove(&tag);
    }

    /// What the chat stack on the right shows: (thread tag | "placeholder" | None, placeholder pane).
    fn right_side(&self) -> (Option<String>, Option<Value>) {
        let panes = list_panes();
        let Some(mine) = self.my_pane(&panes) else { return (None, None) };
        let (mut shown, mut holder) = (None, None);
        for p in &panes {
            if p.b("is_plugin") || p.get("tab_id") != mine.get("tab_id") || pane_id(p) == pane_id(&mine) {
                continue;
            }
            let title = p.st("title");
            let is_holder = title.starts_with(CHATS_PLACEHOLDER);
            if is_holder {
                holder = Some(p.clone());
            }
            if !p.b("is_suppressed") && !p.b("exited") {
                if let Some(tag) = pane_tag(title) {
                    shown = Some(tag);
                } else if is_holder {
                    shown = Some("placeholder".into());
                }
            }
        }
        (shown, holder)
    }

    /// Show this thread on the right without leaving the board: its chat if it's open,
    /// otherwise the placeholder, which then offers to open it.
    fn preview(&mut self, t: &Obj) {
        write_selection(Some(t));
        let mut p = thread_panes().remove(t.st("tag"));
        if p.is_none() {
            p = self.right_side().1;
        }
        if let (Some(p), Some(me)) = (&p, &self.me) {
            zj(&["action", "focus-pane-id", &format!("terminal_{}", pane_id(p))]);
            zj(&["action", "focus-pane-id", &format!("terminal_{me}")]);
        }
        let is_chat = p.as_ref().map(|p| tag_re().is_match(p.st("title"))).unwrap_or(false);
        self.shown = Some(if is_chat { t.st("tag").to_string() } else { "placeholder".into() });
        self.quiet_until = now_f() + 1.5; // our own change: don't read it back as the user's
    }

    /// The user switched chats on the right (clicked a title, moved focus): move the cursor there.
    fn follow_right(&mut self) -> bool {
        if now_f() < self.quiet_until {
            return false;
        }
        let (shown, _) = self.right_side();
        let Some(shown) = shown else { return false };
        if Some(&shown) == self.shown.as_ref() {
            return false;
        }
        self.shown = Some(shown.clone());
        if shown == "placeholder" {
            return false;
        }
        match self.rows.iter().position(|t| t.st("tag") == shown) {
            Some(i) => {
                self.sel = i;
                true
            }
            None => false,
        }
    }

    /// Threads without a pane aren't in Zellij's inbox, so the board raises them itself.
    fn notify_unopened(&mut self) {
        let open_tags = thread_panes();
        for t in self.sh.all_threads() {
            let (tag, new) = (t.st("tag").to_string(), t.st("state").to_string());
            let old = self.prev_states.insert(tag.clone(), new.clone());
            let Some(old) = old else { continue };
            if old == new || open_tags.contains_key(&tag) {
                continue;
            }
            let title = format!("T3: {}", t.s("title").unwrap_or("thread"));
            if new == "needs_you" {
                signal_needs_you(&title, "the agent is asking you a question");
            } else if new == "limited" {
                signal_needs_you(&title, "usage limit reached");
            } else if (old == "running" || old == "waiting") && (new == "done" || new == "failed") {
                signal_needs_you(&title, if new == "done" { "reply ready" } else { "turn failed" });
            }
        }
    }

    fn focus(&mut self, t: &Obj) {
        match thread_panes().remove(t.st("tag")) {
            Some(p) => {
                let tab = str_id(p.get("tab_id"));
                if !tab.is_empty() {
                    zj(&["action", "go-to-tab-by-id", &tab]);
                }
                zj(&["action", "focus-pane-id", &format!("terminal_{}", pane_id(&p))]);
            }
            None => self.open_pane(t, true),
        }
    }

    // ── ui ─────────────────────────────────────────────────────────────────
    fn draw(&mut self) {
        let w = width();
        let h = term_size().1;
        let open_panes = if in_zellij() { thread_panes() } else { HashMap::new() };
        let multi = self.sh.envs.len() > 1;
        let (mut body, mut sel_line, mut last_group): (Vec<String>, usize, Option<&str>) = (vec![], 0, None);
        for (i, t) in self.rows.iter().enumerate() {
            let s = style(t.st("state"));
            if last_group != Some(s.label) {
                if !body.is_empty() {
                    body.push(String::new());
                }
                body.push(c(&format!("{};1", s.col), &format!(" {}", s.label.to_uppercase())));
                last_group = Some(s.label);
            }
            let mut where_ = t.st("project").to_string();
            if multi && !t.b("env_local") {
                where_ = if where_.is_empty() { t.st("env_label").into() } else { format!("{}/{where_}", t.st("env_label")) };
            }
            let snoozed = parse_iso(t.s("snoozedUntil")).map(|d| d > Utc::now()).unwrap_or(false);
            let meta = format!("{}{} · {}", if snoozed { "zz " } else { "" }, one_line(&where_, (w / 3).max(8)), ago(t.s("updatedAt")));
            let title = one_line(t.st("title"), (w as i64 - clen(&meta) as i64 - 6).max(8) as usize);
            let mark = if open_panes.contains_key(t.st("tag")) { c(s.col, s.glyph) } else { c(DIM, s.glyph) };
            let pad = (w as i64 - clen(&meta) as i64 - 4 - clen(&title) as i64).max(1) as usize;
            let mut line = format!(" {mark} {title}{}{}", " ".repeat(pad), c(DIM, &meta));
            if i == self.sel {
                sel_line = body.len();
                line = format!("\x1b[7m{line}");
            }
            body.push(format!("{line}\x1b[0m"));
        }
        if self.rows.is_empty() {
            body = vec![String::new(), c(DIM, "  Nothing open. Press n to start a thread.")];
        }
        let mut foot = vec![String::new()];
        {
            let data = self.sh.data.lock().unwrap();
            for e in &self.sh.envs {
                match data.get(&e.id) {
                    Some(d) if d.error.is_some() => foot.push(c(
                        "38;5;160",
                        &format!(" ✗ {}", one_line(&format!("{}: {}", e.label, d.error.as_deref().unwrap()), w - 4)),
                    )),
                    Some(d) if d.skipped > 0 => foot.push(c(
                        "38;5;214",
                        &format!(
                            " ! {}",
                            one_line(&format!("{}: {} threads unreadable (old T3), run `t3 update` there", e.label, d.skipped), w - 4)
                        ),
                    )),
                    Some(_) => {}
                    None => foot.push(c(DIM, &format!(" … {}: loading", e.label))),
                }
            }
        }
        foot.push(c(DIM, " jk move · ⏎ open · n new · o web"));
        foot.push(c(DIM, " s settle · z snooze · a all · q quit"));
        if !self.msg.is_empty() {
            foot.push(format!(" {}", self.msg));
        }
        let room = (h as i64 - 2 - foot.len() as i64).max(3) as usize;
        self.top = self.top.min(if sel_line > 0 { sel_line - 1 } else { 0 });
        if sel_line >= self.top + room {
            self.top = sel_line + 1 - room;
        }
        self.top = self.top.min(body.len().saturating_sub(room));
        let shown: Vec<String> = body.iter().skip(self.top).take(room).cloned().collect();
        let envs = if multi { format!(" · {} machines", self.sh.envs.len()) } else { String::new() };
        let more = if body.len() > room { format!(" {}/{}", self.sel + 1, self.rows.len()) } else { String::new() };
        let mut lines = vec![format!("{}{}", c(BOLD, " T3 "), c(DIM, &format!("chats{envs}{more}"))), String::new()];
        let n = shown.len();
        lines.extend(shown);
        lines.extend(std::iter::repeat(String::new()).take(room.saturating_sub(n)));
        lines.extend(foot);
        let clear = if self.size != Some((w, h)) { "\x1b[2J" } else { "" };
        self.size = Some((w, h));
        let out: Vec<String> = lines.iter().take(h).map(|l| format!("{l}\x1b[K")).collect();
        let mut o = std::io::stdout().lock();
        let _ = write!(o, "{clear}\x1b[H{}\x1b[J", out.join("\n"));
        let _ = o.flush();
    }

    fn env_of(&self, t: &Obj) -> Option<Env> {
        self.sh.envs.iter().find(|e| e.id == t.st("env")).cloned()
    }

    /// Show a line in the footer at once (before a slow call).
    fn say(&mut self, m: String) {
        self.msg = m;
        self.size = None; // full redraw: a widget may have drawn over the board
        self.draw();
    }

    /// Refetch one machine in the background, so the board doesn't wait on the relay.
    fn refetch(&self, env: Env) {
        let sh = self.sh.clone();
        std::thread::spawn(move || {
            if let Ok(api) = T3::new() {
                sh.fetch(&api, &env);
            }
        });
    }

    /// New thread: machine, project (type to filter, ↑↓ / Ctrl+P / Ctrl+N), then the message,
    /// all drawn in the board pane so paste and every key work.
    fn new_thread(&mut self, keys: &mut Keys, raw: Option<&Raw>) {
        let envs: Vec<Env> = {
            let data = self.sh.data.lock().unwrap();
            self.sh.envs.iter().filter(|e| data.get(&e.id).map(|d| d.error.is_none()).unwrap_or(false)).cloned().collect()
        };
        if envs.is_empty() {
            return self.say(c("38;5;160", "no machine to start a thread on"));
        }
        // steps: machine -> project -> message; Esc goes back one step
        let (mut env_i, mut proj): (Option<usize>, Option<Obj>) = (if envs.len() == 1 { Some(0) } else { None }, None);
        let mut draft = String::new(); // kept when going back to change the project
        loop {
            let Some(ei) = env_i else {
                let items: Vec<String> =
                    envs.iter().map(|e| format!("{}{}", e.label, if e.local { " (this machine)" } else { "" })).collect();
                match pick(keys, "New thread: machine", &items, "") {
                    Some(i) => env_i = Some(i),
                    None => return,
                }
                continue;
            };
            let env = envs[ei].clone();
            let (mut projects, threads) = {
                let data = self.sh.data.lock().unwrap();
                let d = data.get(&env.id).cloned().unwrap_or_default();
                (d.projects, d.threads)
            };
            let Some(p) = proj.clone() else {
                projects.sort_by_key(|p| p.st("title").to_lowercase());
                let items: Vec<String> = projects.iter().map(|p| format!("{}  ({})", p.st("title"), p.st("workspaceRoot"))).collect();
                match pick(keys, &format!("New thread on {}: project", env.label), &items, "") {
                    Some(i) => proj = Some(projects[i].clone()),
                    None if envs.len() == 1 => return,
                    None => env_i = None,
                }
                continue;
            };
            let opts = EditOpts {
                title: &format!("New thread · {} · {}", env.label, p.st("title")),
                label: "Message",
                multiline: true,
                initial: &draft,
                raw,
            };
            match edit(keys, &opts) {
                Ok(msg) => return self.launch(&env, &p, &threads, msg),
                Err(d) => {
                    draft = d;
                    proj = None;
                }
            }
        }
    }

    fn launch(&mut self, env: &Env, proj: &Obj, threads: &[Obj], msg: String) {
        // older servers (0.1.6) require a title; newer ones replace it once generateTitle is done
        let title = if msg.trim().is_empty() { "New thread".into() } else { one_line(msg.trim().lines().next().unwrap_or(""), 60) };
        let mut args = json!({"environmentId": if env.local { None } else { Some(&env.id) }, "projectId": proj.st("id"),
                              "message": msg, "title": title, "generateTitle": true});
        if !proj.b("defaultModelSelection") {
            // reuse the newest thread's model on that machine
            let mut recent = threads.to_vec();
            recent.sort_by(|a, b| b.st("updatedAt").cmp(a.st("updatedAt")));
            if let Some(last) = recent.iter().find(|t| t.s("model").is_some()) {
                args["modelSelection"] = json!({"instanceId": last.get("providerInstanceId"), "model": last.st("model")});
            }
        }
        self.say(c(DIM, "starting thread…"));
        let res = match self.api.call_t("t3_thread_launch", 120.0, args) {
            Ok(r) => r,
            Err(e) => return self.say(c("38;5;160", &format!("start failed: {e}"))),
        };
        self.msg.clear();
        let api = if env.local { &self.api } else { &self.remote_api };
        self.sh.fetch(api, env);
        let tid = res.st("threadId").to_string();
        if let Some(t) = self.sh.all_threads().into_iter().find(|t| !tid.is_empty() && t.st("threadId") == tid) {
            self.open_pane(&t, true);
        }
    }

    /// settle / unsettle / snooze / unsnooze, on whichever machine the thread lives.
    fn organize(&mut self, t: &Obj, action: &str, until: Option<chrono::DateTime<chrono::Local>>) {
        let Some(env) = self.env_of(t) else { return };
        let title = one_line(t.st("title"), 40);
        let until_iso = until.map(|u| u.with_timezone(&Utc).to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        self.say(c(DIM, &format!("{action}…")));
        let api = if env.local { &self.api } else { &self.remote_api };
        let res = api.call(
            "t3_thread_organize",
            json!({"environmentId": if env.local { None } else { Some(&env.id) }, "threadId": t.st("threadId"),
                   "action": action, "snoozedUntil": until_iso}),
        );
        if let Err(e) = res {
            return self.say(c("38;5;160", &format!("{action} failed: {e}")));
        }
        {
            // show it now; the refetch confirms
            let mut data = self.sh.data.lock().unwrap();
            if let Some(row) = data.get_mut(&env.id).and_then(|d| d.threads.iter_mut().find(|r| r.st("tag") == t.st("tag"))) {
                match action {
                    "settle" => drop(row.insert("settled".into(), true.into())),
                    "unsettle" => drop(row.insert("settled".into(), false.into())),
                    "snooze" => drop(row.insert("snoozedUntil".into(), until_iso.clone().into())),
                    _ => drop(row.insert("snoozedUntil".into(), Value::Null)),
                }
                set_state(row);
            }
        }
        let done = match (action, until) {
            ("snooze", Some(u)) => format!("snoozed until {}: {title}", u.format("%a %H:%M")),
            _ => format!("{action}d: {title}"),
        };
        self.msg = c(DIM, &done);
        self.refetch(env);
    }

    fn snooze_menu(&mut self, keys: &mut Keys, t: &Obj) {
        use chrono::{Datelike, Local, TimeZone};
        let now = Local::now();
        let at9 = |days: u64| {
            let d = now.date_naive() + chrono::Days::new(days);
            Local.from_local_datetime(&d.and_hms_opt(9, 0, 0).unwrap()).earliest()
        };
        let monday = 7 - now.weekday().num_days_from_monday() as u64; // next Monday, a week ahead on Mondays
        let mut opts: Vec<(String, Option<chrono::DateTime<Local>>)> = vec![
            ("1 hour".into(), Some(now + chrono::Duration::hours(1))),
            ("3 hours".into(), Some(now + chrono::Duration::hours(3))),
            ("Tomorrow 9:00".into(), at9(1)),
            ("Monday 9:00".into(), at9(monday)),
            ("Custom: hours from now…".into(), None),
        ];
        if monday == 1 {
            opts.remove(3); // Sunday: Monday 9:00 is tomorrow 9:00
        }
        let snoozed = parse_iso(t.s("snoozedUntil")).map(|d| d > Utc::now()).unwrap_or(false);
        if snoozed {
            opts.insert(0, ("Unsnooze".into(), None));
        }
        let items: Vec<String> = opts
            .iter()
            .map(|(l, at)| match at {
                Some(at) => format!("{l}  ({})", at.format("%a %d %b %H:%M")),
                None => l.clone(),
            })
            .collect();
        let Some(i) = pick(keys, &format!("Snooze: {}", one_line(t.st("title"), 60)), &items, "") else { return };
        let (label, at) = opts[i].clone();
        if label == "Unsnooze" {
            return self.organize(t, "unsnooze", None);
        }
        let at = match at {
            Some(at) => at,
            None => {
                let o = EditOpts {
                    title: &format!("Snooze: {}", one_line(t.st("title"), 60)),
                    label: "Hours from now (2, 1.5, 90m, 2d)",
                    multiline: false,
                    initial: "",
                    raw: None,
                };
                let Ok(s) = edit(keys, &o) else { return };
                match parse_span(&s) {
                    Some(d) => now + d,
                    None => return self.say(c("38;5;160", &format!("not a duration: {s}"))),
                }
            }
        };
        self.organize(t, "snooze", Some(at));
    }

    pub fn run(mut self) -> R<()> {
        let local = self.sh.envs.iter().find(|e| e.local).cloned().expect("local environment");
        self.sh.fetch(&self.api, &local);
        for env in self.sh.envs.iter().filter(|e| !e.local).cloned() {
            let (sh, every) = (self.sh.clone(), self.args.remote_every);
            std::thread::spawn(move || {
                let Ok(api) = T3::new() else { return }; // one client per machine, so a slow relay doesn't hold up the others
                while !sh.stop.load(Ordering::SeqCst) {
                    sh.fetch(&api, &env);
                    let end = now_f() + every;
                    while now_f() < end && !sh.stop.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            });
        }
        let raw = Raw::enter();
        print!("\x1b[?25l");
        let mut keys = Keys::default();
        let (mut last_local, mut last_sync) = (now_f(), 0.0);
        let (mut preview_at, mut previewed): (f64, Option<String>) = (0.0, None);
        let split = self.args.layout == "split";
        loop {
            if now_f() - last_local > self.args.local_every {
                self.sh.fetch(&self.api, &local);
                last_local = now_f();
            }
            let threads = self.sh.all_threads();
            let cur_key = self.rows.get(self.sel).map(|t| t.st("tag").to_string());
            self.rows = self.visible(threads.clone());
            if let Some(k) = cur_key {
                // keep the cursor on the same thread when the order changes
                if let Some(i) = self.rows.iter().position(|t| t.st("tag") == k) {
                    self.sel = i;
                }
            }
            self.sel = self.sel.min(self.rows.len().saturating_sub(1));
            if in_zellij() && now_f() - last_sync > 2.0 {
                if self.args.auto {
                    self.sync(&threads);
                }
                self.notify_unopened();
                last_sync = now_f();
            }
            if split && in_zellij() && !self.rows.is_empty() && self.follow_right() {
                previewed = Some(self.rows[self.sel].st("tag").to_string());
            }
            if split && !self.rows.is_empty() && now_f() >= preview_at && previewed.as_deref() != Some(self.rows[self.sel].st("tag")) {
                let t = self.rows[self.sel].clone();
                previewed = Some(t.st("tag").to_string());
                self.preview(&t);
            }
            self.draw();
            let Some(k) = keys.next(if previewed.is_none() { 0.25 } else { 1.0 }) else {
                if keys.closed {
                    break; // the pane's terminal is gone
                }
                continue;
            };
            let cur = self.rows.get(self.sel).cloned();
            let mut widget = false; // a widget drew over the board
            match k {
                Key::Char('q') | Key::Ctrl('c') => break,
                Key::Char('j') | Key::Down | Key::Ctrl('n') | Key::Char('k') | Key::Up | Key::Ctrl('p') => {
                    let down = matches!(k, Key::Char('j') | Key::Down | Key::Ctrl('n'));
                    self.sel = if down { (self.sel + 1).min(self.rows.len().saturating_sub(1)) } else { self.sel.saturating_sub(1) };
                    preview_at = now_f() + 0.25;
                    previewed = None;
                }
                Key::Enter | Key::Ctrl('j') | Key::Char('l') if cur.is_some() => {
                    let cur = cur.unwrap();
                    self.focus(&cur);
                    self.shown = Some(cur.st("tag").to_string());
                    self.quiet_until = now_f() + 1.5;
                    write_selection(Some(&cur));
                }
                Key::Char('a') => {
                    self.sh.show_all.fetch_xor(true, Ordering::SeqCst);
                    last_local = 0.0;
                    let sh = self.sh.clone();
                    std::thread::spawn(move || {
                        if let Ok(api) = T3::new() {
                            for e in sh.envs.iter().filter(|e| !e.local) {
                                sh.fetch(&api, e);
                            }
                        }
                    });
                }
                Key::Char('n') => {
                    self.msg.clear();
                    self.new_thread(&mut keys, raw.as_ref());
                    widget = true;
                }
                Key::Char('s') if cur.is_some() => {
                    let cur = cur.unwrap();
                    let action = if cur.st("state") == "settled" { "unsettle" } else { "settle" };
                    self.organize(&cur, action, None);
                }
                Key::Char('z') if cur.is_some() => {
                    self.msg.clear();
                    self.snooze_menu(&mut keys, &cur.unwrap());
                    widget = true;
                }
                Key::Char('o') => {
                    if let Some(cur) = cur {
                        if cur.st("link").starts_with("http") {
                            xdg_open(cur.st("link"));
                        }
                    }
                }
                Key::Esc => self.msg.clear(),
                _ => {}
            }
            if widget {
                self.size = None; // repaint the whole board
                print!("\x1b[?25l");
            }
        }
        self.sh.stop.store(true, Ordering::SeqCst);
        if let Some(r) = &raw {
            r.off();
        }
        print!("\x1b[?25h\n");
        let _ = std::io::stdout().flush();
        Ok(())
    }
}

/// "2", "1.5", "2h", "90m", "2d" -> a span of time (a bare number is hours).
fn parse_span(s: &str) -> Option<chrono::Duration> {
    let s = s.trim().to_lowercase().replace(' ', "");
    let (num, unit) = match s.char_indices().find(|(_, ch)| ch.is_ascii_alphabetic()) {
        Some((i, _)) => (&s[..i], &s[i..]),
        None => (s.as_str(), "h"),
    };
    let n: f64 = num.replace(',', ".").parse().ok().filter(|n: &f64| *n > 0.0 && n.is_finite())?;
    let mins = match unit {
        "m" | "min" | "mins" | "minute" | "minutes" => n,
        "h" | "hr" | "hrs" | "hour" | "hours" => n * 60.0,
        "d" | "day" | "days" => n * 1440.0,
        _ => return None,
    };
    (mins <= 60.0 * 24.0 * 365.0).then(|| chrono::Duration::seconds((mins * 60.0).round() as i64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans() {
        assert_eq!(parse_span("2"), Some(chrono::Duration::hours(2)));
        assert_eq!(parse_span("1.5"), Some(chrono::Duration::minutes(90)));
        assert_eq!(parse_span(" 90m "), Some(chrono::Duration::minutes(90)));
        assert_eq!(parse_span("2d"), Some(chrono::Duration::days(2)));
        assert_eq!(parse_span("3 hours"), Some(chrono::Duration::hours(3)));
        assert_eq!(parse_span("soon"), None);
        assert_eq!(parse_span("0"), None);
    }
}

/// `t3z list`: every thread on every machine, with its state.
pub fn cmd_list(all: bool) -> R<()> {
    let api = T3::new()?;
    let (_, envs) = api.environments()?;
    let sh = Shared::new(envs.clone());
    for env in &envs {
        let eid = if env.local { None } else { Some(env.id.as_str()) };
        let mut threads: Vec<Obj> = match api.threads(eid, if all { None } else { Some(false) }, 100, None) {
            Ok(t) => t.iter().map(|t| norm(t, env)).collect(),
            Err(e) => {
                println!("{}", c("38;5;160", &format!("✗ {}: {e}", env.label)));
                continue;
            }
        };
        sh.add_tails(env, &mut threads);
        for t in threads {
            if t.st("relationshipToParent") == "subagent" && !all {
                continue;
            }
            let s = style(t.st("state"));
            println!(
                "{} {:<9} {:>4}  {:<14} {}",
                c(s.col, s.glyph),
                s.label,
                ago(t.s("updatedAt")),
                take(&env.label, 14),
                one_line(t.st("title"), 60)
            );
        }
    }
    Ok(())
}

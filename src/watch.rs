//! One thread, followed live: `t3z watch` (terminal view with a reply prompt) and `t3z bridge`
//! (JSON lines for the Neovim view: events out on stdout, commands in on stdin).
use crate::api::*;
use crate::render::*;
use crate::util::*;
use crate::zellij::*;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub const LOCAL_POLL: f64 = 1.0;
pub const REMOTE_POLL: f64 = 3.0; // seconds between watcher polls
const MAX_FETCH: u64 = 20 * 1024 * 1024;
const IMAGE_EXTS: &[&str] = &[".png", ".jpg", ".jpeg", ".gif", ".webp"];

#[derive(Default)]
struct WState {
    printed: HashMap<String, &'static str>,
    cursor: i64, // afterPosition for the next read
    last_state: Option<String>,
    last_run: Option<String>,
    running: Vec<(String, String)>, // item id -> what it's doing, in insertion order
    thread: Obj,
    tail_items: Vec<Value>,
}

impl WState {
    fn set_running(&mut self, id: &str, what: String) {
        match self.running.iter_mut().find(|(k, _)| k == id) {
            Some(e) => e.1 = what,
            None => self.running.push((id.to_string(), what)),
        }
    }
    fn last_running(&self) -> Option<&str> {
        self.running.last().map(|(_, v)| v.as_str())
    }
}

type Printer = Box<dyn rustyline::ExternalPrinter + Send>;

pub struct Watcher {
    api: T3,
    env: String,
    envinfo: Env,
    tid: String,
    bridge: bool,
    history: i64,
    exit_when_settled: bool,
    pane_id: Option<String>,
    st: Mutex<WState>,
    out: Mutex<()>,
    verbose: AtomicBool,
    fast_until: Mutex<f64>,
    stop: AtomicBool,
    ready: AtomicBool,
    printer: Mutex<Option<Printer>>,
    fetching: Mutex<HashSet<PathBuf>>,
    last_status: Mutex<Option<(String, String)>>,
}

impl Watcher {
    pub fn new(thread_id: &str, env: Option<&str>, verbose: bool, history: i64, exit_when_settled: bool, bridge: bool) -> R<Arc<Self>> {
        let api = T3::new()?;
        let (local, envs) = api.environments()?;
        let env = env.map(String::from).unwrap_or(local);
        let envinfo = envs
            .iter()
            .find(|e| e.id == env)
            .cloned()
            .unwrap_or_else(|| Env { id: env.clone(), label: take(&env, 8), local: false });
        let w = Arc::new(Watcher {
            api,
            env,
            envinfo,
            tid: thread_id.to_string(),
            bridge,
            history,
            exit_when_settled,
            pane_id: std::env::var("ZELLIJ_PANE_ID").ok().filter(|s| !s.is_empty()),
            st: Mutex::new(WState { cursor: -1, ..Default::default() }),
            out: Mutex::new(()),
            verbose: AtomicBool::new(verbose),
            fast_until: Mutex::new(0.0),
            stop: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            printer: Mutex::new(None),
            fetching: Mutex::new(HashSet::new()),
            last_status: Mutex::new(None),
        });
        if bridge {
            let w2 = Arc::downgrade(&w);
            set_osc_sink(Box::new(move |seq| {
                if let Some(w) = w2.upgrade() {
                    w.event("osc", json!({"seq": seq}));
                }
            }));
        }
        Ok(w)
    }

    fn env_arg(&self) -> &str {
        &self.env
    }

    // ── output ─────────────────────────────────────────────────────────────
    /// A JSON event for nvim (bridge only).
    fn event(&self, t: &str, fields: Value) {
        let mut m = obj(fields);
        m.insert("t".into(), t.into());
        let _g = self.out.lock().unwrap();
        let mut o = std::io::stdout().lock();
        let _ = writeln!(o, "{}", Value::Object(m));
        let _ = o.flush();
    }

    fn emit(&self, text: &str) {
        if self.bridge {
            static ANSI: OnceLock<Regex> = OnceLock::new();
            let text = ANSI.get_or_init(|| Regex::new(r"\x1b\[[0-9;]*m").unwrap()).replace_all(text, "");
            if !text.trim().is_empty() {
                let mut lines: Vec<&str> = text.split('\n').collect();
                lines.push("");
                self.event("append", json!({"lines": lines}));
            }
            return;
        }
        let _g = self.out.lock().unwrap();
        if self.ready.load(Ordering::SeqCst) {
            if let Some(p) = self.printer.lock().unwrap().as_mut() {
                let _ = p.print(format!("\r\x1b[2K{text}\n"));
                return;
            }
        }
        let mut o = std::io::stdout().lock();
        let _ = write!(o, "\r\x1b[2K{text}\n");
        let _ = o.flush();
    }

    fn prompt(&self) -> String {
        let st = self.st.lock().unwrap();
        let state = st.last_state.clone().unwrap_or_else(|| "idle".into());
        let s = style(&state);
        let mut extra = String::new();
        if state == "running" {
            if let Some(r) = st.last_running() {
                extra = format!(" {}", one_line(r, (width() / 2).saturating_sub(12).max(10)));
            }
        }
        format!("{}{}{}", c(s.col, &format!("{} {}", s.glyph, s.label)), c(DIM, &extra), c(BOLD, " › "))
    }

    fn header(&self, t: &Obj) {
        if self.bridge {
            let g = |k: &str| t.get(k).cloned().unwrap_or(Value::Null);
            self.event(
                "meta",
                json!({"title": t.s("title").unwrap_or("untitled"), "machine": self.envinfo.label,
                       "local": self.envinfo.local, "model": g("model"), "worktree": g("worktreePath"),
                       "link": g("link")}),
            );
            return;
        }
        let where_ = format!("{}{}", self.envinfo.label, if self.envinfo.local { "" } else { " (linked)" });
        let info: Vec<&str> = [Some(where_.as_str()), t.s("model"), t.s("worktreePath")].into_iter().flatten().collect();
        let _g = self.out.lock().unwrap();
        let mut o = std::io::stdout().lock();
        let _ = write!(
            o,
            "\x1b[2J\x1b[H{}\n{}\n{}\n{}\n",
            c(BOLD, t.s("title").unwrap_or("untitled")),
            c(DIM, &info.join(" · ")),
            c(DIM, "Type a reply, Enter to send (end a line with \\ for more). /help for commands."),
            c(DIM, &"─".repeat(width().min(100)))
        );
        let _ = o.flush();
    }

    fn bell(&self) {
        // stdout carries JSON only in the bridge; the bell goes elsewhere
        if self.bridge {
            let _ = std::io::stderr().write_all(b"\x07");
        } else {
            let _g = self.out.lock().unwrap();
            let _ = std::io::stdout().write_all(b"\x07");
            let _ = std::io::stdout().flush();
        }
    }

    // ── polling ────────────────────────────────────────────────────────────
    fn read(&self, after: i64, limit: i64) -> R<Obj> {
        self.api.call(
            "t3_thread_read",
            json!({"environmentId": self.env_arg(), "threadId": self.tid, "view": "activity",
                   "maxCharsPerItem": 20000, "afterPosition": after, "limit": limit}),
        )
    }

    pub fn poll_once(self: &Arc<Self>, initial: bool) -> R<()> {
        let mut st = self.st.lock().unwrap();
        let mut initial = initial;
        loop {
            if initial {
                // forward reads only: older linked servers reject the "newest first" form
                let count = self.read(0, 1)?.get("thread").map(|t| t.i("itemCount")).unwrap_or(0);
                st.cursor = (-1i64).max(count - self.history - 1);
            }
            // -1 = from the very first item; older servers only take >= 0 (and lose item 0)
            let d = match self.read(st.cursor, 100) {
                Ok(d) => d,
                Err(e) if st.cursor >= 0 => return Err(e),
                Err(_) => {
                    st.cursor = 0;
                    self.read(0, 100)?
                }
            };
            let items = d.arr("items");
            let more = d.b("hasMore");
            let mut t = norm(&obj(d.get("thread").cloned().unwrap_or(Value::Null)), &self.envinfo);
            st.tail_items.extend(items.iter().cloned());
            let n = st.tail_items.len();
            if n > 30 {
                st.tail_items.drain(..n - 30);
            }
            if initial {
                self.header(&t);
            }
            let verbose = self.verbose.load(Ordering::SeqCst);
            let mut open_positions = vec![];
            for it in &items {
                let iid = it.st("itemId").to_string();
                let pos = it.i("position");
                let seen = st.printed.get(&iid).copied();
                let ask = is_ask(it.st("type"));
                if !is_final(it) {
                    open_positions.push(pos);
                    let what = it
                        .s("title")
                        .map(String::from)
                        .or_else(|| it.s("text").map(|t| t.split('\n').next().unwrap_or("").to_string()).filter(|s| !s.is_empty()))
                        .unwrap_or_else(|| it.st("type").to_string());
                    st.set_running(&iid, what);
                    if ask && seen != Some("ask") {
                        st.printed.insert(iid.clone(), "ask");
                        let out = self.render(it, verbose).unwrap_or_default();
                        self.emit(&out);
                    }
                    continue;
                }
                st.running.retain(|(k, _)| k != &iid);
                if seen == Some("final") {
                    continue;
                }
                st.printed.insert(iid.clone(), "final");
                if ask && seen == Some("ask") {
                    self.emit(&c(DIM, "  ◆ answered"));
                    continue;
                }
                if let Some(out) = self.render(it, verbose) {
                    self.emit(&out);
                }
            }
            let last = items.iter().map(|i| i.i("position")).fold(st.cursor, i64::max);
            // re-read unfinished items next time; otherwise continue after the newest
            st.cursor = open_positions.iter().min().map(|p| p - 1).unwrap_or(last);
            if needs_tail(&t) {
                let tail = tail_state(&st.tail_items, t.s("latestRunId"));
                set_tail(&mut t, tail);
                set_state(&mut t);
            }
            let state = t.st("state").to_string();
            if state != "running" && state != "waiting" {
                st.running.clear();
            }
            let run = t.s("latestRunId").map(String::from);
            if Some(&state) != st.last_state.as_ref() || run != st.last_run {
                let mut old = st.last_state.clone();
                let o = old.as_deref();
                if !matches!(o, None | Some("running") | Some("waiting")) && (state == "done" || state == "failed") && run != st.last_run {
                    old = Some("running".into()); // a short turn ran entirely between two polls
                }
                self.on_transition(old.as_deref(), &state, &t);
                st.last_state = Some(state.clone());
                st.last_run = run;
                if let Some(p) = &self.pane_id {
                    if in_zellij() {
                        zj(&["action", "rename-pane", "-p", p, &pane_name(&t)]);
                    }
                }
                if !initial {
                    self.emit(&c(DIM, &format!("  ── {}", style(&state).label)));
                }
            }
            if self.bridge {
                self.on_state(&t, &st);
            }
            st.thread = t;
            if !more {
                return Ok(());
            }
            initial = false;
        }
    }

    fn on_state(&self, t: &Obj, st: &WState) {
        let state = t.st("state");
        let s = style(state);
        let detail = if state == "running" { st.last_running().map(|d| one_line(d, 80)).unwrap_or_default() } else { String::new() };
        let status = (state.to_string(), detail.clone());
        let mut last = self.last_status.lock().unwrap();
        if last.as_ref() != Some(&status) {
            *last = Some(status);
            self.event(
                "state",
                json!({"state": state, "glyph": s.glyph, "label": s.label, "detail": detail,
                       "title": t.s("title").unwrap_or("untitled")}),
            );
        }
    }

    fn on_transition(&self, old: Option<&str>, new: &str, t: &Obj) {
        let title = t.s("title").unwrap_or("T3 thread");
        let ask = if new == "limited" { "usage limit reached" } else { "the agent is asking you a question" };
        // waiting = still working, for the inbox
        let same = |s: &str| -> String {
            match s {
                "waiting" => "running".into(),
                "limited" => "needs_you".into(),
                s => s.into(),
            }
        };
        let new = same(new);
        let Some(old) = old.map(same) else {
            if new == "running" {
                signal_turn_start(&format!("t3: {title}"));
            }
            return;
        };
        if new == "running" && old != "running" {
            signal_turn_start(&format!("t3: {title}"));
        } else if old == "running" && ["done", "failed", "settled", "idle"].contains(&new.as_str()) {
            signal_turn_end(new != "failed");
            if new != "failed" && done_mode() != "done" {
                signal_needs_you(&format!("T3: {title}"), "reply ready");
            }
        }
        if new == "needs_you" && old != "needs_you" {
            signal_needs_you(&format!("T3: {title}"), ask);
            self.bell();
        }
        if new == "failed" && old != "running" && old != "failed" {
            signal_turn_end(false);
        }
    }

    fn interval(&self) -> f64 {
        let base = if self.envinfo.local { LOCAL_POLL } else { REMOTE_POLL };
        let fast = matches!(self.st.lock().unwrap().last_state.as_deref(), Some("running" | "waiting" | "needs_you"));
        if fast || now_f() < *self.fast_until.lock().unwrap() {
            base
        } else {
            base * 3.0
        }
    }

    fn sleep_or_stop(&self, secs: f64) -> bool {
        let end = now_f() + secs;
        while now_f() < end {
            if self.stop.load(Ordering::SeqCst) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        !self.stop.load(Ordering::SeqCst)
    }

    fn poll_loop(self: Arc<Self>) {
        let mut errors = 0;
        // poll quickly while the agent works; idle chats (esp. over the relay) check in less often
        while self.sleep_or_stop(self.interval()) {
            match self.poll_once(false) {
                Ok(()) => {
                    errors = 0;
                    let settled = self.st.lock().unwrap().last_state.as_deref() == Some("settled");
                    if self.exit_when_settled && settled {
                        if self.bridge {
                            self.event("settled", json!({})); // nvim closes the pane
                        } else {
                            self.emit(&c(DIM, "thread settled, closing pane"));
                            std::thread::sleep(Duration::from_millis(1500));
                            std::process::exit(0);
                        }
                        return;
                    }
                }
                Err(e) => {
                    // keep the pane alive across hiccups; say so once
                    errors += 1;
                    if errors == 1 || errors % 20 == 0 {
                        if self.bridge {
                            self.event("error", json!({"msg": e.msg()}));
                        } else {
                            self.emit(&c("38;5;160", &format!("  t3z: {e}")));
                        }
                    }
                }
            }
        }
    }

    fn render(self: &Arc<Self>, it: &Value, verbose: bool) -> Option<String> {
        if !self.bridge {
            return render_item(it, verbose);
        }
        let out = render_md(it, verbose)?;
        let typ = it.st("type");
        if typ != "user_message" && typ != "assistant_message" {
            return Some(out);
        }
        let remote = !self.envinfo.local;
        let m = image_map();
        let by_remote = m.get("by_remote").cloned().unwrap_or(json!({}));
        let mut lines: Vec<String> = vec![];
        let mut shown: HashSet<String> = HashSet::new();
        for line in out.split('\n') {
            let (name, path) = if let Some(h) = attached_re().captures(line.trim()) {
                if typ != "user_message" {
                    lines.push(line.to_string());
                    continue;
                }
                (h[1].to_string(), h[2].to_string())
            } else if let Some(h) = md_image_re().captures(line) {
                (h[1].to_string(), h[2].to_string())
            } else {
                lines.push(line.to_string());
                continue;
            };
            let name = if name.is_empty() {
                Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            } else {
                name
            };
            let mut local = by_remote.s(&path).map(String::from); // something t3z itself sent there
            if local.is_none() && !remote && Path::new(&path).is_file() {
                local = Some(path.clone());
            }
            if local.is_none() && remote && IMAGE_EXTS.iter().any(|e| path.to_lowercase().ends_with(e)) {
                // copied in the background; nvim draws it on arrival
                local = Some(self.fetch(&path).to_string_lossy().into_owned());
            }
            match local {
                Some(l) => {
                    lines.push(format!("![{name}]({l})"));
                    lines.push(String::new());
                    shown.insert(l);
                }
                None => lines.push(line.to_string()),
            }
        }
        if typ == "user_message" {
            let key = text_key(&self.tid, it.st("text"));
            if let Some(list) = m.get("by_text").and_then(|b| b.get(&key)).and_then(|l| l.as_array()) {
                for l in list.iter().filter_map(|l| l.as_str()) {
                    if !shown.contains(l) && Path::new(l).is_file() {
                        lines.push(format!("![image]({l})"));
                        lines.push(String::new());
                    }
                }
            }
        }
        Some(lines.join("\n"))
    }

    /// Copy an image from the thread's machine into the local cache, in the background.
    /// Returns the cache path at once; tells nvim ("image") when the file is there.
    fn fetch(self: &Arc<Self>, remote: &str) -> PathBuf {
        let local = remote_cache_path(&self.env, remote);
        {
            let mut inflight = self.fetching.lock().unwrap();
            if local.is_file() || inflight.contains(&local) {
                return local;
            }
            inflight.insert(local.clone());
        }
        let (w, remote, local2) = (self.clone(), remote.to_string(), local.clone());
        std::thread::spawn(move || {
            let _ = std::fs::create_dir_all(remote_cache());
            let q = shell_quote(&remote);
            let cmd = format!("test -f {q} && test $(stat -c %s {q}) -le {MAX_FETCH} && cat {q}");
            let child = ssh_cmd(&ssh_host(&w.envinfo), &cmd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
            if let Some(out) = child.ok().and_then(|c| wait_with_timeout(c, Duration::from_secs(120))) {
                if out.status.success() && !out.stdout.is_empty() {
                    let tmp = PathBuf::from(format!("{}.part", local2.display()));
                    if std::fs::write(&tmp, &out.stdout).is_ok() && std::fs::rename(&tmp, &local2).is_ok() {
                        w.event("image", json!({"path": local2.to_string_lossy()}));
                    }
                }
            }
        });
        local
    }

    // ── commands ───────────────────────────────────────────────────────────
    fn bump(&self) {
        *self.fast_until.lock().unwrap() = now_f() + 60.0;
    }

    fn send_text(&self, text: &str) -> R<Obj> {
        self.api.call(
            "t3_thread_send",
            json!({"environmentId": self.env_arg(), "threadId": self.tid, "message": text, "mode": "auto"}),
        )
    }

    fn pending(&self) -> R<Vec<(String, Vec<Value>)>> {
        let lst = self.api.call(
            "t3_pending_request",
            json!({"action": "list", "environmentId": self.env_arg(), "threadId": self.tid}),
        )?;
        let mut out = vec![];
        for rid in request_ids(&lst) {
            let req = self.api.call(
                "t3_pending_request",
                json!({"action": "read", "environmentId": self.env_arg(), "threadId": self.tid, "requestId": rid}),
            )?;
            out.push((rid, request_questions(&req)));
        }
        Ok(out)
    }

    fn respond(&self, rid: &str, answers: &Value) -> R<Obj> {
        self.api.call(
            "t3_pending_request",
            json!({"action": "respond", "environmentId": self.env_arg(), "threadId": self.tid,
                   "requestId": rid, "answers": answers}),
        )
    }

    fn settle(&self) -> R<Obj> {
        self.api.call(
            "t3_thread_organize",
            json!({"environmentId": self.env_arg(), "threadId": self.tid, "action": "settle"}),
        )
    }

    fn interrupt(&self) -> R<Obj> {
        self.api.call("t3_thread_interrupt", json!({"environmentId": self.env_arg(), "threadId": self.tid}))
    }

    /// One bridge command from nvim.
    fn handle(self: &Arc<Self>, msg: &Value) {
        let cmd = msg.st("cmd");
        let res: R<()> = (|| {
            let files = msg.arr("files");
            match cmd {
                "send" if !files.is_empty() => {
                    self.bump();
                    self.send_with_files(msg.st("text"), &files)?;
                }
                "send" if !msg.st("text").trim().is_empty() => {
                    self.bump();
                    self.send_text(msg.st("text"))?;
                }
                "settle" => {
                    self.settle()?;
                    self.event("info", json!({"msg": "settled"}));
                }
                "stop" => {
                    self.interrupt()?;
                }
                "questions" => {
                    let reqs: Vec<Value> =
                        self.pending()?.into_iter().map(|(rid, qs)| json!({"requestId": rid, "questions": qs})).collect();
                    self.event("questions", json!({"requests": reqs}));
                }
                "answer" => {
                    self.respond(msg.st("requestId"), msg.get("answers").unwrap_or(&Value::Null))?;
                    self.event("info", json!({"msg": "answered"}));
                }
                "verbose" => {
                    let v = !self.verbose.fetch_xor(true, Ordering::SeqCst);
                    self.event("info", json!({"msg": format!("verbose {}", if v { "on" } else { "off" })}));
                }
                _ => {}
            }
            Ok(())
        })();
        if let Err(e) = res {
            let hint = if e.msg().contains("limit") {
                " (t3z's sign-in allows less than this thread's mode: run `t3z login`, pick Full access)"
            } else {
                ""
            };
            self.event("error", json!({"msg": format!("{cmd} failed: {e}{hint}")}));
        }
    }

    /// Threads on this machine: real T3 attachments (they show in the app and on the phone).
    /// Linked machines: T3 can't carry attachments over a link yet, so copy each file there
    /// over SSH and tell the agent where it is, the way T3 words its own attachments.
    fn send_with_files(&self, text: &str, files: &[Value]) -> R<()> {
        let mut found = vec![];
        for f in files {
            let path = expand_user(f.st("path"));
            if !path.is_file() {
                return err(format!("no such file: {}", path.display()));
            }
            let fname = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let mime = mime_guess::from_path(&path).first().map(|m| m.essence_str().to_string());
            let mime = mime.unwrap_or_else(|| "application/octet-stream".into());
            let kind = if ["image/png", "image/jpeg", "image/gif", "image/webp"].contains(&mime.as_str()) { "image" } else { "file" };
            found.push((path, f.s("name").map(String::from).unwrap_or(fname), mime, kind));
        }
        if self.envinfo.local {
            let mut atts = vec![];
            for (path, name, mime, kind) in &found {
                let data = std::fs::read(path).map_err(|e| T3Error::Other(format!("{}: {e}", path.display())))?;
                let up = self.api.call(
                    "t3_attachment_prepare_upload",
                    json!({"upload": {"type": kind, "name": name, "mimeType": mime, "sizeBytes": data.len()}}),
                )?;
                let url = match up.s("uploadUrl") {
                    Some(u) => u.to_string(),
                    None => server_origin()?.trim_end_matches('/').to_string() + up.st("relativeUrl"),
                };
                ureq::post(&url)
                    .timeout(Duration::from_secs(60))
                    .set("Content-Type", mime)
                    .set("Authorization", &format!("Bearer {}", self.api.token))
                    .send_bytes(&data)
                    .map_err(|e| T3Error::Other(format!("uploading {name}: {e}")))?;
                atts.push(json!({"type": kind, "id": up.st("attachmentId"), "name": name, "mimeType": mime,
                                 "sizeBytes": data.len()}));
            }
            self.api.call(
                "t3_thread_send_attachments",
                json!({"threadId": self.tid, "message": text, "attachments": atts}),
            )?;
            let local: Vec<String> =
                found.iter().filter(|f| f.3 == "image").map(|f| f.0.to_string_lossy().into_owned()).collect();
            if !local.is_empty() {
                let key = text_key(&self.tid, text);
                remember_images(|m| set_in(m, "by_text", &key, json!(local)));
            }
            self.event("info", json!({"msg": format!("sent with {} attachment(s)", atts.len())}));
            return Ok(());
        }
        let host = ssh_host(&self.envinfo);
        let mut notes = vec![];
        for (path, name, _mime, kind) in &found {
            let remote = format!("/tmp/t3z/{}{}", take(&random_hex(), 12), suffix_lower(&path.to_string_lossy()));
            let fh = std::fs::File::open(path).map_err(|e| T3Error::Other(e.to_string()))?;
            let child = ssh_cmd(&host, &format!("mkdir -p /tmp/t3z && cat > {}", shell_quote(&remote)))
                .stdin(fh)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn();
            let out = child.ok().and_then(|c| wait_with_timeout(c, Duration::from_secs(120)));
            if !out.as_ref().map(|o| o.status.success()).unwrap_or(false) {
                let stderr = out.map(|o| String::from_utf8_lossy(&o.stderr).trim().to_string()).unwrap_or("timed out".into());
                return err(format!(
                    "copying {name} to {host} over SSH failed: {} (set the SSH host for {} in {})",
                    take(&stderr, 200),
                    self.envinfo.label,
                    conf_dir().join("hosts.json").display()
                ));
            }
            notes.push(format!(
                "[Attached {} \"{name}\" is saved at: {remote}]",
                if *kind == "image" { "image" } else { "file" }
            ));
            if *kind == "image" {
                let l = path.to_string_lossy().into_owned();
                remember_images(|m| set_in(m, "by_remote", &remote, json!(l)));
            }
        }
        let message = format!(
            "{}{}",
            if text.trim().is_empty() { String::new() } else { format!("{}\n\n", text.trim_end()) },
            notes.join("\n")
        );
        self.send_text(&message)?;
        self.event("info", json!({"msg": format!("sent; {} file(s) copied to {host}:/tmp/t3z", notes.len())}));
        Ok(())
    }

    // ── bridge main ────────────────────────────────────────────────────────
    pub fn run_bridge(self: Arc<Self>) {
        if let Err(e) = self.poll_once(true) {
            self.event("error", json!({"msg": e.msg()}));
            return;
        }
        self.ready.store(true, Ordering::SeqCst);
        let w = self.clone();
        std::thread::spawn(move || w.poll_loop());
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
            let w = self.clone();
            std::thread::spawn(move || w.handle(&msg));
        }
        self.stop.store(true, Ordering::SeqCst);
    }

    // ── plain terminal view ────────────────────────────────────────────────
    fn red(&self, s: &str) {
        self.emit(&c("38;5;160", s));
    }

    fn dim(&self, s: &str) {
        self.emit(&c(DIM, s));
    }

    fn send_bg(self: &Arc<Self>, text: String) {
        self.bump();
        let w = self.clone();
        std::thread::spawn(move || {
            if let Err(e) = w.send_text(&text) {
                let hint = if e.msg().contains("limit") {
                    "\n  t3z's sign-in allows less than this thread's mode: run `t3z login` and pick Full access"
                } else {
                    ""
                };
                w.red(&format!("  send failed: {e}{hint}"));
            }
        });
    }

    /// Answer the agent's open question(s) with Zellij prompt popups.
    fn answer(&self) {
        let reqs = match self.pending() {
            Ok(r) => r,
            Err(e) => return self.red(&format!("  {e}")),
        };
        if reqs.is_empty() {
            return self.dim("  nothing to answer (permission approvals need the app: /open)");
        }
        for (rid, questions) in reqs {
            let mut answers = serde_json::Map::new();
            for q in &questions {
                let title = q.s("header").unwrap_or("Question");
                let question = one_line(q.st("question"), 70);
                let labels: Vec<String> =
                    q.arr("options").iter().filter_map(|o| o.s("label").map(String::from)).collect();
                let pick = if !labels.is_empty() {
                    let mut items = labels.clone();
                    items.push("Other…".into());
                    match prompt_choose(&format!("{title}: {question}"), &items) {
                        None => return,
                        Some(p) if p == "Other…" => prompt_input(title, &question),
                        p => p,
                    }
                } else {
                    prompt_input(title, &question)
                };
                let Some(pick) = pick else { return };
                let key = q.s("id").or(q.s("question")).unwrap_or("").to_string();
                answers.insert(key, pick.into());
            }
            if answers.is_empty() {
                return self.dim("  can't read that request here: /open");
            }
            let shown: Vec<String> = answers.values().filter_map(|v| v.as_str().map(String::from)).collect();
            match self.respond(&rid, &Value::Object(answers)) {
                Ok(_) => self.dim(&format!("  ◆ answered: {}", shown.join("; "))),
                Err(e) => self.red(&format!("  answer failed: {e}")),
            }
        }
    }

    /// A /command; false = quit.
    fn command(self: &Arc<Self>, line: &str) -> bool {
        let (cmd, _arg) = line[1..].split_once(' ').unwrap_or((&line[1..], ""));
        let t = self.st.lock().unwrap().thread.clone();
        match cmd {
            "q" | "quit" | "exit" => return false,
            "help" => self.dim(
                "/answer    answer the agent's question (popups)\n\
                 /settle    settle this thread (closes the pane, on every device)\n\
                 /stop      interrupt the running turn\n\
                 /open      open in the browser (approvals, diffs, attachments)\n\
                 /edit      write a long reply in $EDITOR\n\
                 /v         toggle verbose (reasoning)\n\
                 /shell     shell pane in the thread's folder (this machine only)\n\
                 /redraw    clear and redraw\n\
                 /quit      close this pane (the thread keeps going on the server)",
            ),
            "answer" => self.answer(),
            "settle" => match self.settle() {
                Ok(_) => self.dim("  settled"),
                Err(e) => self.red(&format!("  {e}")),
            },
            "stop" => {
                if let Err(e) = self.interrupt() {
                    self.red(&format!("  {e}"));
                }
            }
            "open" => {
                let link = t.st("link");
                if link.starts_with("http") {
                    xdg_open(link);
                }
                self.dim(&format!("  {}", if link.is_empty() { "no link" } else { link }));
            }
            "edit" => {
                let path = std::env::temp_dir().join(format!("t3z-{}.md", take(&random_hex(), 12)));
                let _ = std::fs::write(&path, "");
                let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "vi".into());
                let _ = Command::new(editor).arg(&path).status();
                let text = std::fs::read_to_string(&path).unwrap_or_default().trim().to_string();
                let _ = std::fs::remove_file(&path);
                if !text.is_empty() {
                    self.send_bg(text);
                }
            }
            "v" => {
                let v = !self.verbose.fetch_xor(true, Ordering::SeqCst);
                self.dim(&format!("  verbose {}", if v { "on" } else { "off" }));
            }
            "shell" => {
                let wt = t.st("worktreePath");
                if self.envinfo.local && !wt.is_empty() && Path::new(wt).is_dir() {
                    let sh = std::env::var("SHELL").unwrap_or_else(|_| "sh".into());
                    zj(&["run", "--cwd", wt, "--", &sh]);
                } else {
                    self.dim("  the thread's folder isn't on this machine");
                }
            }
            "redraw" => {
                {
                    let mut st = self.st.lock().unwrap();
                    st.printed.clear();
                    st.cursor = -1;
                }
                if let Err(e) = self.poll_once(true) {
                    self.red(&format!("  t3z: {e}"));
                }
            }
            _ => self.dim(&format!("  unknown command /{cmd}")),
        }
        true
    }

    pub fn run_plain(self: Arc<Self>) -> R<()> {
        self.poll_once(true)?;
        let mut rl = rustyline::DefaultEditor::new().map_err(|e| T3Error::Other(e.to_string()))?;
        if let Ok(p) = rl.create_external_printer() {
            *self.printer.lock().unwrap() = Some(Box::new(p));
        }
        self.ready.store(true, Ordering::SeqCst);
        let w = self.clone();
        std::thread::spawn(move || w.poll_loop());
        let mut buf: Vec<String> = vec![];
        loop {
            let p = if buf.is_empty() { self.prompt() } else { c(DIM, "… ") };
            let line = match rl.readline(&p) {
                Ok(l) => l,
                Err(rustyline::error::ReadlineError::Interrupted) => {
                    buf.clear();
                    continue;
                }
                Err(_) => break,
            };
            if buf.is_empty() && !line.starts_with('/') {
                // drop the echoed input; the transcript shows it as "› you"
                let _g = self.out.lock().unwrap();
                let _ = std::io::stdout().write_all(b"\x1b[1A\r\x1b[2K");
                let _ = std::io::stdout().flush();
            }
            if let Some(l) = line.strip_suffix('\\') {
                buf.push(l.to_string());
                continue;
            }
            buf.push(line);
            let text = buf.join("\n").trim().to_string();
            buf.clear();
            if text.is_empty() {
                continue;
            }
            let _ = rl.add_history_entry(text.as_str());
            if text.starts_with('/') && !text.contains('\n') {
                if !self.command(&text) {
                    break;
                }
                continue;
            }
            self.send_bg(text);
        }
        self.stop.store(true, Ordering::SeqCst);
        Ok(())
    }
}

// ── images and files ───────────────────────────────────────────────────────
fn attached_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"^\[Attached (?:image|file) "(.*?)" is saved at: (\S+)\]\s*$"#).unwrap())
}

fn md_image_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^\s*!\[(.*?)\]\((/[^)\s]+)\)\s*$").unwrap())
}

fn image_map_path() -> PathBuf {
    cache_dir().join("images.json")
}

/// Which local files went with what t3z sent, so the transcript can show them:
/// by_text: hash(thread + message) -> [local paths]   (threads on this machine)
/// by_remote: remote /tmp/t3z path -> local path       (threads on linked machines)
fn image_map() -> Value {
    std::fs::read_to_string(image_map_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({"by_text": {}, "by_remote": {}}))
}

fn remember_images(update: impl FnOnce(&mut Value)) {
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock().unwrap();
    let mut m = image_map();
    update(&mut m);
    let _ = std::fs::create_dir_all(cache_dir());
    let _ = std::fs::write(image_map_path(), m.to_string());
}

fn set_in(m: &mut Value, section: &str, key: &str, v: Value) {
    if !m.get(section).map(|s| s.is_object()).unwrap_or(false) {
        m[section] = json!({});
    }
    m[section][key] = v;
}

fn text_key(tid: &str, text: &str) -> String {
    sha1_hex(&format!("{tid}\n{}", text.trim()))
}

fn remote_cache() -> PathBuf {
    cache_dir().join("remote")
}

fn remote_cache_path(env_id: &str, remote: &str) -> PathBuf {
    let digest = take(&sha1_hex(&format!("{env_id}:{remote}")), 16);
    remote_cache().join(format!("{digest}{}", suffix_lower(remote)))
}

/// ssh with a shared connection (ControlMaster), so repeated copies/fetches are quick.
fn ssh_cmd(host: &str, remote_cmd: &str) -> Command {
    let ctl = cache_dir().join("ssh-%C");
    let _ = std::fs::create_dir_all(cache_dir());
    let mut c = Command::new("ssh");
    c.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=8", "-o", "ControlMaster=auto", "-o"])
        .arg(format!("ControlPath={}", ctl.display()))
        .args(["-o", "ControlPersist=120", host, remote_cmd]);
    c
}

/// SSH host for a linked machine: ~/.config/t3z/hosts.json ({"<label or env id>": "host"}),
/// else the machine's T3 label (works when it's a hostname, an ssh alias or a tailnet name).
fn ssh_host(env: &Env) -> String {
    let hosts = std::fs::read_to_string(conf_dir().join("hosts.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(json!({}));
    hosts.s(&env.id).or(hosts.s(&env.label)).unwrap_or(&env.label).to_string()
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

fn expand_user(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None if p == "~" => home(),
        None => PathBuf::from(p),
    }
}

fn random_hex() -> String {
    use std::io::Read;
    let mut b = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_match_python() {
        // values computed with the Python t3z
        assert_eq!(text_key("t1", " hello \n"), sha1_hex("t1\nhello"));
        assert_eq!(shell_quote("/tmp/t3z/a b.png"), "'/tmp/t3z/a b.png'");
        assert_eq!(shell_quote("/tmp/t3z/ab.png"), "/tmp/t3z/ab.png");
        assert!(attached_re().is_match("[Attached image \"x.png\" is saved at: /tmp/t3z/abc.png]"));
        assert!(md_image_re().is_match("![x](/tmp/a.png)"));
    }
}

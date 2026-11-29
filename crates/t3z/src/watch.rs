//! One thread, followed live: `t3z watch` (terminal view with a reply prompt) and `t3z bridge`
//! (JSON lines for the Neovim view: events out on stdout, commands in on stdin).
use crate::api::*;
use t3z_render::*;
use crate::util::*;
use crate::zellij::*;
use chrono::Utc;
use regex::Regex;
use t3z_follow::{Config as FollowConfig, Follower, Meta, Next, Phase, ReadError, ReadRequest, ThreadEvent};
use t3z_model::ThreadKey;
use t3z_ops::images::{by_remote, sent_with};
use t3z_ops::{remote_cache_path, send_with_files, FileSpec, ImageMap, RemoteFiles, SendCtx, SshRemoteFiles, T3Uploads, MAX_FETCH};
use t3z_signals::{Attention, Ctx as SignalCtx, DoneMode, Snapshot, Tracker};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// The followed thread: the pure follower (transcript cursor, items, states) and the inbox
/// signal tracker.
struct WState {
    f: Follower,
    signals: Tracker,
}

type Printer = Box<dyn rustyline::ExternalPrinter + Send>;

pub struct Watcher {
    api: T3,
    env: String,
    envinfo: Env,
    tid: String,
    key: ThreadKey,
    bridge: bool,
    exit_when_settled: bool,
    pane_id: Option<String>,
    st: Mutex<WState>,
    /// Held for a whole poll, so the poll loop and `/redraw` don't interleave reads.
    polling: Mutex<()>,
    out: Mutex<()>,
    verbose: AtomicBool,
    stop: AtomicBool,
    ready: AtomicBool,
    printer: Mutex<Option<Printer>>,
    fetching: Mutex<HashSet<PathBuf>>,
    remote: SshRemoteFiles,
    images: ImageMap,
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
        let key = ThreadKey::new(env.clone(), thread_id).map_err(|e| T3Error::Local(format!("{env}:{thread_id}: {e}")))?;
        let f = Follower::new(FollowConfig { env: envinfo.clone(), history });
        let w = Arc::new(Watcher {
            api,
            env,
            envinfo,
            tid: thread_id.to_string(),
            key,
            bridge,
            exit_when_settled,
            pane_id: std::env::var("ZELLIJ_PANE_ID").ok().filter(|s| !s.is_empty()),
            st: Mutex::new(WState { f, signals: Tracker::new() }),
            polling: Mutex::new(()),
            out: Mutex::new(()),
            verbose: AtomicBool::new(verbose),
            stop: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            printer: Mutex::new(None),
            fetching: Mutex::new(HashSet::new()),
            remote: SshRemoteFiles::new(cache_dir()),
            images: ImageMap::new(ImageMap::default_path()),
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
        let state = st.f.state().map(|s| s.as_str()).unwrap_or("idle");
        let s = style(state);
        let mut extra = String::new();
        if state == "running" {
            if let Some(r) = st.f.running_label() {
                extra = format!(" {}", one_line(r, (width() / 2).saturating_sub(12).max(10)));
            }
        }
        format!("{}{}{}", c(s.col, &format!("{} {}", s.glyph, s.label)), c(DIM, &extra), c(BOLD, " › "))
    }

    fn header(&self, m: &Meta) {
        let title = m.title.as_deref().unwrap_or("untitled");
        if self.bridge {
            self.event(
                "meta",
                json!({"title": title, "machine": self.envinfo.label, "local": self.envinfo.local,
                       "model": m.model, "worktree": m.worktree, "link": m.link}),
            );
            return;
        }
        let where_ = format!("{}{}", self.envinfo.label, if self.envinfo.local { "" } else { " (linked)" });
        let info: Vec<&str> = [Some(where_.as_str()), m.model.as_deref(), m.worktree.as_deref()].into_iter().flatten().collect();
        let _g = self.out.lock().unwrap();
        let mut o = std::io::stdout().lock();
        let _ = write!(
            o,
            "\x1b[2J\x1b[H{}\n{}\n{}\n{}\n",
            c(BOLD, title),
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
    fn read(&self, req: ReadRequest) -> R<Obj> {
        self.api.tool(
            "t3_thread_read",
            json!({"environmentId": self.env_arg(), "threadId": self.tid, "view": "activity",
                   "maxCharsPerItem": 20000, "afterPosition": req.after_position, "limit": req.limit}),
        )
    }

    /// One poll: read pages until the follower is done. `initial` starts over (header, all
    /// items). Returns whether the thread is settled.
    pub fn poll_once(self: &Arc<Self>, initial: bool) -> R<bool> {
        let _poll = self.polling.lock().unwrap();
        let mut req = {
            let mut st = self.st.lock().unwrap();
            if initial {
                st.f.reset();
            }
            st.f.start_poll()
        };
        let mut settled = false;
        loop {
            let res = self.read(req);
            // what the old watcher fell back from: any failure of a read from -1
            let kind = if req.after_position < 0 { ReadError::Rejected } else { ReadError::Transient };
            let mut st = self.st.lock().unwrap();
            let step = st.f.on_read(req, res.as_ref().map_err(|_| kind), Utc::now());
            for ev in step.events {
                settled |= ev == ThreadEvent::Settled;
                self.on_event(&mut st, ev);
            }
            match step.next {
                Next::Read(r) => req = r,
                Next::Done | Next::Stale => return Ok(settled),
                Next::Failed => return Err(res.err().unwrap_or_else(|| T3Error::Local("read failed".into()))),
            }
        }
    }

    fn on_event(self: &Arc<Self>, st: &mut WState, ev: ThreadEvent) {
        match ev {
            ThreadEvent::Header(m) => self.header(&m),
            ThreadEvent::Item { item, phase } => {
                let verbose = self.verbose.load(Ordering::SeqCst);
                match phase {
                    Phase::Ask => {
                        let out = self.render(&item, verbose).unwrap_or_default();
                        self.emit(&out);
                    }
                    Phase::AnsweredAsk => self.emit(&c(DIM, "  ◆ answered")),
                    Phase::Final => {
                        if let Some(out) = self.render(&item, verbose) {
                            self.emit(&out);
                        }
                    }
                }
            }
            ThreadEvent::Transition { new, run_id, initial, thread, .. } => {
                let snap = Snapshot { state: new, run_id, title: thread.s("title").map(String::from) };
                // TODO(05): replaced by t3z-hub (which knows seen and snoozed) once chats run on the daemon
                let ctx = SignalCtx { seen: false, snoozed: false, done_mode: DoneMode::parse(&done_mode()), now: Utc::now() };
                for a in st.signals.observe(&self.key, snap, &ctx) {
                    match a {
                        Attention::Bell => self.bell(),
                        a => signal(&a),
                    }
                }
                if let Some(p) = &self.pane_id {
                    if in_zellij() {
                        zj(&["action", "rename-pane", "-p", p, &pane_name(&thread)]);
                    }
                }
                if !initial {
                    self.emit(&c(DIM, &format!("  ── {}", new.style().label)));
                }
            }
            ThreadEvent::State { state, detail, title } => {
                if self.bridge {
                    let s = state.style();
                    self.event(
                        "state",
                        json!({"state": state.as_str(), "glyph": s.glyph, "label": s.label, "detail": detail, "title": title}),
                    );
                }
            }
            ThreadEvent::Settled => {}
        }
    }

    fn interval(&self) -> f64 {
        self.st.lock().unwrap().f.interval(Utc::now()).as_secs_f64()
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
                Ok(settled) => {
                    errors = 0;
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
            return render_item(it, verbose, width());
        }
        let out = render_md(it, verbose)?;
        Some(rewrite_images(out, it, &mut BridgeImages { w: self, map: None }))
    }

    /// Copy an image from the thread's machine into the local cache, in the background.
    /// Returns the cache path at once; tells nvim ("image") when the file is there.
    fn fetch(self: &Arc<Self>, remote: &str) -> PathBuf {
        let local = remote_cache_path(&remote_cache(), &self.env, remote);
        {
            let mut inflight = self.fetching.lock().unwrap();
            if local.is_file() || inflight.contains(&local) {
                return local;
            }
            inflight.insert(local.clone());
        }
        let (w, remote, local2) = (self.clone(), remote.to_string(), local.clone());
        std::thread::spawn(move || {
            let host = t3z_ops::ssh_host(&w.envinfo, &t3z_ops::remote::hosts_file());
            if w.remote.fetch(&host, &remote, &local2, MAX_FETCH).is_ok() {
                w.event("image", json!({"path": local2.to_string_lossy()}));
            }
        });
        local
    }

    // ── commands ───────────────────────────────────────────────────────────
    fn bump(&self) {
        self.st.lock().unwrap().f.bump(Utc::now());
    }

    fn send_text(&self, text: &str) -> R<Obj> {
        self.api.tool(
            "t3_thread_send",
            json!({"environmentId": self.env_arg(), "threadId": self.tid, "message": text, "mode": "auto"}),
        )
    }

    fn pending(&self) -> R<Vec<(String, Vec<Value>)>> {
        let lst = self.api.tool(
            "t3_pending_request",
            json!({"action": "list", "environmentId": self.env_arg(), "threadId": self.tid}),
        )?;
        let mut out = vec![];
        for rid in request_ids(&lst) {
            let req = self.api.tool(
                "t3_pending_request",
                json!({"action": "read", "environmentId": self.env_arg(), "threadId": self.tid, "requestId": rid}),
            )?;
            out.push((rid, request_questions(&req)));
        }
        Ok(out)
    }

    fn respond(&self, rid: &str, answers: &Value) -> R<Obj> {
        self.api.tool(
            "t3_pending_request",
            json!({"action": "respond", "environmentId": self.env_arg(), "threadId": self.tid,
                   "requestId": rid, "answers": answers}),
        )
    }

    fn settle(&self) -> R<Obj> {
        self.api.tool(
            "t3_thread_organize",
            json!({"environmentId": self.env_arg(), "threadId": self.tid, "action": "settle"}),
        )
    }

    fn interrupt(&self) -> R<Obj> {
        self.api.tool("t3_thread_interrupt", json!({"environmentId": self.env_arg(), "threadId": self.tid}))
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
            let hint = if matches!(e, T3Error::ModeDenied { .. }) {
                " (t3z's sign-in allows less than this thread's mode: run `t3z login`, pick Full access)"
            } else {
                ""
            };
            self.event("error", json!({"msg": format!("{cmd} failed: {e}{hint}")}));
        }
    }

    /// Send with attachments (t3z-ops): T3 attachments on this machine, SSH copies to linked
    /// ones. Tells nvim how it went.
    fn send_with_files(&self, text: &str, files: &[Value]) -> R<()> {
        let files: Vec<FileSpec> = files.iter().map(FileSpec::from_value).collect();
        let uploads = T3Uploads { api: &self.api, origin: self.api.origin().to_string(), token: self.api.token.clone() };
        let hosts = t3z_ops::remote::hosts_file();
        let ctx = SendCtx {
            env: &self.envinfo,
            thread_id: &self.tid,
            uploads: &uploads,
            remote: &self.remote,
            images: &self.images,
            hosts_file: &hosts,
        };
        let info = send_with_files(&ctx, text, &files)?;
        self.event("info", json!({"msg": info}));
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
                let hint = if matches!(e, T3Error::ModeDenied { .. }) {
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
        let t = self.st.lock().unwrap().f.thread().clone();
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
        let mut rl = rustyline::DefaultEditor::new().map_err(|e| T3Error::Local(e.to_string()))?;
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
/// Image lookups for the Neovim view: the image map file, local files, background SSH fetches.
struct BridgeImages<'a> {
    w: &'a Arc<Watcher>,
    map: Option<Value>, // read on first use
}

impl BridgeImages<'_> {
    fn map(&mut self) -> &Value {
        self.map.get_or_insert_with(|| self.w.images.load())
    }
}

impl ImageResolver for BridgeImages<'_> {
    fn resolve(&mut self, path: &str) -> Option<String> {
        if let Some(l) = by_remote(self.map(), path) {
            return Some(l.to_string()); // something t3z itself sent there
        }
        let remote = !self.w.envinfo.local;
        if !remote && Path::new(path).is_file() {
            return Some(path.to_string());
        }
        if remote && is_image_path(path) {
            // copied in the background; nvim draws it on arrival
            return Some(self.w.fetch(path).to_string_lossy().into_owned());
        }
        None
    }

    fn sent_with(&mut self, text: &str) -> Vec<String> {
        let tid = self.w.tid.clone();
        sent_with(self.map(), &tid, text)
    }
}

fn remote_cache() -> PathBuf {
    cache_dir().join("remote")
}

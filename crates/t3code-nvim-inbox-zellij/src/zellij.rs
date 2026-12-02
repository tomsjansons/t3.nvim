//! [`ZellijInbox`]: the IO around [`crate::core`].
//!
//! Three threads, so the hub never waits on Zellij:
//! - the **worker** owns the [`Core`]: the hub's calls, the events stream and command results
//!   all come to it on one channel, and it wakes for the core's timers;
//! - the **runner** carries out Zellij commands one at a time, in order (the bounce's two
//!   focus changes must not overtake each other), each as `zellij --session <s> …` with every
//!   `ZELLIJ*` variable removed (rev 3 C4: the daemon belongs to no pane);
//! - the **watcher** keeps `zellij --session <s> events --type pane_focused tab_focused
//!   pane_closed client_attached client_detached` running, restarting it with backoff when it
//!   ends (the session isn't up yet, or Zellij restarted it).
use crate::core::{Action, Config, Core, Input, Ms};
use crate::events::{parse_created, parse_event, parse_list_panes};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use t3code_nvim_inbox::{Attention, EventSink, Inbox, InboxCaps, InboxContext, InboxEntry};
use t3code_nvim_model::ThreadKey;

/// The event types the watcher asks for.
pub const EVENT_TYPES: [&str; 5] = ["pane_focused", "tab_focused", "pane_closed", "client_attached", "client_detached"];

/// A log line sink (the daemon's log).
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// How to run things.
#[derive(Clone)]
pub struct ZellijOpts {
    /// The `zellij` binary.
    pub zellij: PathBuf,
    /// The notifier pane's command, without the key: `[<t3code-nvim>, "notify-pane", "--socket", <s>]`.
    pub notify_cmd: Vec<OsString>,
    /// The core's tunables.
    pub core: Config,
    /// How long one Zellij command may take before it is killed.
    pub timeout: Duration,
    /// The longest pause between restarts of the events stream.
    pub max_backoff: Duration,
    /// Where to log.
    pub log: Log,
}

impl ZellijOpts {
    /// Defaults for running `notify_cmd` panes, logging nowhere.
    pub fn new(notify_cmd: Vec<OsString>) -> ZellijOpts {
        ZellijOpts {
            zellij: "zellij".into(),
            notify_cmd,
            core: Config::default(),
            timeout: Duration::from_secs(5),
            max_backoff: Duration::from_secs(30),
            log: Arc::new(|_| {}),
        }
    }
}

enum Msg {
    In(Input),
    Start(EventSink),
}

/// The Zellij inbox. See the crate docs.
pub struct ZellijInbox {
    tx: Sender<Msg>,
    rx: Option<Receiver<Msg>>,
    opts: ZellijOpts,
    watcher: Arc<Watcher>,
}

impl ZellijInbox {
    /// An inbox that does nothing until [`Inbox::start`] and a context with a session.
    pub fn new(opts: ZellijOpts) -> ZellijInbox {
        let (tx, rx) = channel();
        ZellijInbox { tx, rx: Some(rx), opts, watcher: Arc::new(Watcher::default()) }
    }

    fn send(&self, i: Input) {
        let _ = self.tx.send(Msg::In(i));
    }
}

impl Drop for ZellijInbox {
    fn drop(&mut self) {
        self.watcher.stop();
    }
}

impl Inbox for ZellijInbox {
    fn start(&mut self, events: EventSink) {
        let Some(rx) = self.rx.take() else { return };
        let _ = self.tx.send(Msg::Start(events));
        let (opts, tx, watcher) = (self.opts.clone(), self.tx.clone(), self.watcher.clone());
        let spawned =
            std::thread::Builder::new().name("t3code-nvim-inbox".into()).spawn(move || worker(opts, rx, tx, watcher));
        if let Err(e) = spawned {
            (self.opts.log)(&format!("inbox: could not start: {e}"));
        }
    }
    fn context(&mut self, ctx: &InboxContext) {
        self.send(Input::Context(ctx.clone()));
    }
    fn track(&mut self, key: &ThreadKey, entry: &InboxEntry) {
        self.send(Input::Track(key.clone(), entry.clone()));
    }
    fn update(&mut self, key: &ThreadKey, entry: &InboxEntry) {
        self.send(Input::Update(key.clone(), entry.clone()));
    }
    fn signal(&mut self, key: &ThreadKey, attention: &Attention) {
        self.send(Input::Signal(key.clone(), attention.clone()));
    }
    fn seen(&mut self, key: &ThreadKey) {
        self.send(Input::Seen(key.clone()));
    }
    fn retire(&mut self, key: &ThreadKey) {
        self.send(Input::Retire(key.clone()));
    }
    fn caps(&self) -> InboxCaps {
        InboxCaps { per_thread_entries: true, done_needs_duration: true, activation: true }
    }
}

fn worker(opts: ZellijOpts, rx: Receiver<Msg>, tx: Sender<Msg>, watcher: Arc<Watcher>) {
    let start = Instant::now();
    let ms = || start.elapsed().as_millis() as Ms;
    let mut core = Core::new(opts.core.clone());
    let mut sink: Option<EventSink> = None;
    let (run_tx, run_rx) = channel::<(String, Action)>();
    {
        let (opts, tx) = (opts.clone(), tx.clone());
        let _ =
            std::thread::Builder::new().name("t3code-nvim-inbox-run".into()).spawn(move || runner(opts, run_rx, tx));
    }
    let mut session: Option<String> = None;
    loop {
        let wait = core.next_wake().map(|t| Duration::from_millis(t.saturating_sub(ms())));
        let msg = match wait {
            Some(d) => rx.recv_timeout(d),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let input = match msg {
            Ok(Msg::Start(s)) => {
                sink = Some(s);
                continue;
            }
            Ok(Msg::In(i)) => i,
            Err(RecvTimeoutError::Timeout) => Input::Tick,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        for a in core.handle(ms(), input) {
            match a {
                Action::Session(s) => {
                    (opts.log)(&format!("inbox: session {}", s.as_deref().unwrap_or("(none)")));
                    watcher.watch(&opts, s.clone(), tx.clone());
                    session = s;
                }
                Action::Emit(ev) => {
                    if let Some(f) = &sink {
                        f(ev);
                    }
                }
                other => {
                    if let Some(s) = &session {
                        let _ = run_tx.send((s.clone(), other));
                    }
                }
            }
        }
    }
    watcher.stop();
}

/// `zellij --session <session> <args>`, without our Zellij addressing.
fn zellij_cmd(opts: &ZellijOpts, session: &str) -> Command {
    let mut c = Command::new(&opts.zellij);
    for (k, _) in std::env::vars_os().filter(|(k, _)| k.to_string_lossy().starts_with("ZELLIJ")) {
        c.env_remove(k);
    }
    c.arg("--session").arg(session).stdin(Stdio::null());
    c
}

/// Run a command to its end (killing it past `timeout`): its stdout when it succeeded.
fn run(mut c: Command, timeout: Duration) -> Result<String, String> {
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_string(&mut s);
        }
        s
    });
    let ereader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = err.as_mut() {
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    let until = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let stdout = reader.join().unwrap_or_default();
    let stderr = ereader.join().unwrap_or_default();
    match status {
        Some(st) if st.success() => Ok(stdout),
        Some(st) => Err(format!("{st}: {}", stderr.trim())),
        None => Err("timed out".into()),
    }
}

fn pane_arg(p: u32) -> String {
    format!("terminal_{p}")
}

fn runner(opts: ZellijOpts, rx: Receiver<(String, Action)>, tx: Sender<Msg>) {
    for (session, a) in rx {
        let mut c = zellij_cmd(&opts, &session);
        match &a {
            Action::Spawn { key, tab, name } => {
                c.args([
                    "run",
                    "--stacked",
                    "--no-focus",
                    "--close-on-exit",
                    "--tab-id",
                    &tab.to_string(),
                    "--name",
                    name,
                    "--",
                ])
                .args(&opts.notify_cmd)
                .arg(key.to_string());
                let res = run(c, opts.timeout);
                let pane = res.as_ref().ok().and_then(|o| parse_created(o));
                if pane.is_none() {
                    (opts.log)(&format!(
                        "inbox: zellij run for {key}: {}",
                        res.err().unwrap_or_else(|| "no pane id".into())
                    ));
                }
                let _ = tx.send(Msg::In(Input::Spawned(key.clone(), pane)));
                continue;
            }
            Action::ListPanes => {
                c.args(["action", "list-panes", "-a", "-j"]);
                let panes = run(c, opts.timeout).ok().and_then(|o| parse_list_panes(&o));
                let _ = tx.send(Msg::In(Input::Panes(panes)));
                continue;
            }
            Action::Rename { pane, name } => c.args(["action", "rename-pane", "-p", &pane_arg(*pane), name]),
            Action::MarkSeen(p) => c.args(["action", "mark-pane-seen", "-p", &pane_arg(*p)]),
            Action::Focus(p) => c.args(["action", "focus-pane-id", &pane_arg(*p)]),
            Action::Close(p) => c.args(["action", "close-pane", "-p", &pane_arg(*p)]),
            Action::IgnoreOutput(p) => c.args(["action", "ignore-pane-output", "-p", &pane_arg(*p)]),
            Action::Session(_) | Action::Emit(_) => continue,
        };
        if let Err(e) = run(c, opts.timeout) {
            (opts.log)(&format!("inbox: {a:?}: {e}"));
        }
    }
}

/// The events stream for the current session (one at a time).
#[derive(Default)]
struct Watcher {
    /// Bumped on every session change: a watcher thread of an older generation stops.
    state: Mutex<(u64, Option<Child>)>,
}

impl Watcher {
    /// Watch `session` (`None`: nothing), replacing any earlier stream.
    fn watch(self: &Arc<Self>, opts: &ZellijOpts, session: Option<String>, tx: Sender<Msg>) {
        let gen = {
            let mut st = self.state.lock().expect("watcher lock");
            st.0 += 1;
            if let Some(mut c) = st.1.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            st.0
        };
        let Some(session) = session else { return };
        let (me, opts) = (self.clone(), opts.clone());
        let _ = std::thread::Builder::new()
            .name("t3code-nvim-inbox-events".into())
            .spawn(move || me.run(opts, session, gen, tx));
    }

    fn current(&self, gen: u64) -> bool {
        self.state.lock().map(|s| s.0 == gen).unwrap_or(false)
    }

    fn stop(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.0 += 1;
            if let Some(mut c) = st.1.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }

    fn run(&self, opts: ZellijOpts, session: String, gen: u64, tx: Sender<Msg>) {
        let mut backoff = Duration::from_millis(500);
        while self.current(gen) {
            let started = Instant::now();
            let mut c = zellij_cmd(&opts, &session);
            c.arg("events").arg("--type").args(EVENT_TYPES).stdout(Stdio::piped()).stderr(Stdio::null());
            match c.spawn() {
                Ok(mut child) => {
                    let out = child.stdout.take();
                    {
                        let mut st = self.state.lock().expect("watcher lock");
                        if st.0 != gen {
                            let _ = child.kill();
                            let _ = child.wait();
                            return;
                        }
                        st.1 = Some(child);
                    }
                    if let Some(out) = out {
                        for line in BufReader::new(out).lines() {
                            let Ok(line) = line else { break };
                            if let Some(ev) = parse_event(&line) {
                                if tx.send(Msg::In(Input::Event(ev))).is_err() {
                                    return;
                                }
                            }
                        }
                    }
                    let mut st = self.state.lock().expect("watcher lock");
                    if st.0 == gen {
                        if let Some(mut c) = st.1.take() {
                            let _ = c.kill();
                            let _ = c.wait();
                        }
                    }
                }
                Err(e) => (opts.log)(&format!("inbox: zellij events: {e}")),
            }
            if !self.current(gen) {
                return;
            }
            let _ = tx.send(Msg::In(Input::StreamLost));
            if started.elapsed() > Duration::from_secs(10) {
                backoff = Duration::from_millis(500);
            }
            // sleep in slices, so a session change stops this thread soon
            let until = Instant::now() + backoff;
            while Instant::now() < until && self.current(gen) {
                std::thread::sleep(Duration::from_millis(50));
            }
            backoff = (backoff * 2).min(opts.max_backoff);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use t3code_nvim_inbox::InboxEvent;
    use t3code_nvim_model::State;

    /// A fake `zellij` that logs its arguments and answers `run` and `events` like 0.46.1.
    fn fake_zellij(dir: &std::path::Path) -> PathBuf {
        let p = dir.join("zellij");
        let log = dir.join("calls");
        let script = format!(
            r#"#!/bin/sh
echo "$@" >> {log}
case "$*" in
  *" run "*) echo terminal_7 ;;
  *" events "*)
    echo '{{"event":"initial_state","panes":[{{"pane_id":"terminal_0","tab_id":0,"title":"nvim"}},{{"pane_id":"terminal_1","tab_id":1,"title":"T3 inbox"}}],"clients":[{{"client_id":1,"tab_id":0,"pane_id":"terminal_0"}}]}}'
    sleep 0.4
    echo '{{"event":"tab_focused","client_id":1,"tab_id":1,"previous_tab_id":0}}'
    echo '{{"event":"pane_focused","client_id":1,"pane_id":"terminal_7","tab_id":1,"previous_pane_id":"terminal_0"}}'
    exec sleep 30 ;;
esac
"#,
            log = log.display()
        );
        std::fs::write(&p, script).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[test]
    fn drives_zellij_through_a_jump() {
        let dir = std::env::temp_dir().join(format!("t3code-nvim-inbox-zellij-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut opts = ZellijOpts::new(vec!["t3code-nvim".into(), "notify-pane".into()]);
        opts.zellij = fake_zellij(&dir);
        let mut inbox = ZellijInbox::new(opts);
        let (etx, erx) = channel();
        let etx = Mutex::new(etx);
        inbox.start(Arc::new(move |e| drop(etx.lock().unwrap().send(e))));
        let key = ThreadKey::new("e", "t1").unwrap();
        inbox.context(&InboxContext {
            session: Some("t3nt-fake".into()),
            main_pane: Some(0),
            home_pane: Some(1),
            viewers: [0].into(),
            panes: Default::default(),
        });
        inbox.track(&key, &InboxEntry { title: "Fix".into(), state: State::Running, machine: None, tag: key.tag() });
        inbox.signal(&key, &Attention::NeedsYou { title: "T3: Fix".into(), body: "reply ready".into() });
        let mut got = vec![];
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until && !got.contains(&InboxEvent::Activated(key.clone())) {
            if let Ok(e) = erx.recv_timeout(Duration::from_millis(100)) {
                got.push(e);
            }
        }
        assert!(got.contains(&InboxEvent::Activated(key.clone())), "{got:?}");
        assert!(got.contains(&InboxEvent::Visibility { pane_id: 0, active: false }), "{got:?}");
        inbox.seen(&key);
        let calls_file = dir.join("calls");
        let want = [
            "ignore-pane-output -p terminal_7",
            "focus-pane-id terminal_1",
            "focus-pane-id terminal_0",
            "mark-pane-seen -p terminal_7",
        ];
        let until = Instant::now() + Duration::from_secs(5);
        let mut calls = String::new();
        while Instant::now() < until {
            calls = std::fs::read_to_string(&calls_file).unwrap_or_default();
            if want.iter().all(|w| calls.contains(w)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let tag = key.tag();
        assert!(calls.contains(&format!(
            "--session t3nt-fake run --stacked --no-focus --close-on-exit --tab-id 1 --name ● Fix [{tag}] -- t3code-nvim notify-pane e:t1"
        )), "{calls}");
        assert!(calls.contains("--session t3nt-fake events --type pane_focused tab_focused pane_closed client_attached client_detached"), "{calls}");
        let at = |s: &str| calls.find(s).unwrap_or_else(|| panic!("{s} in {calls}"));
        assert!(at(want[1]) < at(want[2]) && at(want[2]) < at(want[3]), "in order: {calls}");
        drop(inbox);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

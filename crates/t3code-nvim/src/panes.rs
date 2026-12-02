//! The processes in the "T3 inbox" tab (hidden subcommands, started by the daemon and the
//! layout):
//!
//! - `t3code-nvim notify-pane <key>`: one per tracked thread, made by the Zellij inbox. It says hello
//!   as the thread's `pane` client (with `ZELLIJ_PANE_ID`, rev 3 C5) and writes every `osc`
//!   event to its terminal as is: that is what Zellij's attention tracker reads. It draws a
//!   small card (title and state) for whoever looks.
//! - `t3code-nvim inbox-pane`: the stack's home pane, the session's keep-alive `inbox` client (rev 3
//!   C1). It starts the daemon when there is none and lists the threads that want attention.
//!
//! Both reconnect with backoff, re-run themselves when the daemon is newer, and exit on SIGHUP,
//! a write error on stdout, or when their parent changes (the session was killed: fact 9).
use crate::util::*;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use t3code_nvim_daemon::{connect_or_spawn, ClientError, Conn, ConnectOpts};
use t3code_nvim_model::{State, ThreadKey};
use t3code_nvim_proto::request::{Role, Zellij};
use t3code_nvim_proto::Frame;

#[derive(clap::Args)]
pub struct NotifyArgs {
    /// the thread, `<env>:<thread>`
    key: String,
    /// the daemon's socket (default $T3CODE_NVIM_SOCKET, else $XDG_RUNTIME_DIR/t3code-nvim/sock)
    #[arg(long)]
    socket: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct InboxArgs {
    /// the daemon's socket (default $T3CODE_NVIM_SOCKET, else $XDG_RUNTIME_DIR/t3code-nvim/sock)
    #[arg(long)]
    socket: Option<PathBuf>,
}

/// Exits when the pane is gone: SIGHUP kills us (its default, restored in case a parent
/// ignored it), a closed terminal fails our writes, and a dead Zellij server reparents us.
struct Guard {
    ppid: i32,
}

impl Guard {
    fn new() -> Guard {
        unsafe { libc::signal(libc::SIGHUP, libc::SIG_DFL) };
        Guard { ppid: unsafe { libc::getppid() } }
    }

    fn check(&self) {
        let now = unsafe { libc::getppid() };
        if now == 1 || now != self.ppid {
            std::process::exit(0);
        }
    }

    /// Write to the terminal, or leave.
    fn write(&self, s: &str) {
        let mut o = std::io::stdout().lock();
        if o.write_all(s.as_bytes()).and_then(|_| o.flush()).is_err() {
            std::process::exit(0);
        }
    }
}

/// This pane, from Zellij's variables.
pub fn zellij_here() -> Option<Zellij> {
    let session = std::env::var("ZELLIJ_SESSION_NAME").ok().filter(|s| !s.is_empty())?;
    let pane_id = std::env::var("ZELLIJ_PANE_ID").ok()?.parse().ok()?;
    Some(Zellij { session, pane_id })
}

/// What `exe serve --print-version` says (within 5 s).
fn version_of(exe: &str) -> Option<String> {
    let mut child = std::process::Command::new(exe)
        .args(["serve", "--print-version"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    Some(out.trim().to_string()).filter(|v| !v.is_empty())
}

/// The daemon runs a newer t3code-nvim: the executable to become, if it is a build other than ours
/// (else re-running would meet the same refusal, again and again).
pub fn upgrade_target(exe: Option<&str>, ours: &str, version_of: impl Fn(&str) -> Option<String>) -> Option<String> {
    let exe = exe.filter(|e| std::path::Path::new(e).is_file())?;
    let theirs = version_of(exe)?;
    (theirs != ours).then(|| exe.to_string())
}

/// Become `exe` (same arguments).
fn reexec(exe: &str) -> ! {
    use std::os::unix::process::CommandExt;
    let e = std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec();
    eprintln!("t3code-nvim: {exe}: {e}");
    std::process::exit(1);
}

/// What a pane says while it waits for a restart it can't do itself.
pub const UPDATED: &str = "t3code-nvim was updated: run `t3code-nvim up --fresh`";

/// Connect (retrying with backoff while `guard` holds), calling `idle` between attempts.
fn connect(opts: &ConnectOpts, guard: &Guard, mut idle: impl FnMut(&str)) -> Conn {
    let mut pause = Duration::from_millis(250);
    loop {
        guard.check();
        let wait = match connect_or_spawn(opts) {
            Ok(c) => return c,
            Err(ClientError::Outdated { exe, .. }) => match upgrade_target(exe.as_deref(), &opts.version, version_of) {
                Some(exe) => reexec(&exe),
                None => {
                    idle(UPDATED);
                    Duration::from_secs(30)
                }
            },
            Err(e) => {
                idle(&e.to_string());
                pause
            }
        };
        let until = Instant::now() + wait;
        while Instant::now() < until {
            guard.check();
            std::thread::sleep(Duration::from_millis(100));
        }
        pause = (pause * 2).min(Duration::from_secs(5));
    }
}

// ── notify-pane ─────────────────────────────────────────────────────────────

/// What the card shows, read back from the escapes the pane wrote.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Card {
    pub title: Option<String>,
    pub state: Option<String>,
    pub detail: Option<String>,
}

impl Card {
    /// Learn from one escape (`ESC ] body BEL`).
    pub fn learn(&mut self, data: &str) {
        let body = data.trim_start_matches("\x1b]").trim_end_matches('\x07');
        let mut parts = body.splitn(4, ';');
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some("133"), Some("E"), Some(label), _) => {
                self.title = Some(label.strip_prefix("t3: ").unwrap_or(label).to_string());
                self.state = Some(State::Running.style().label.into());
                self.detail = None;
            }
            (Some("133"), Some("D"), Some(code), _) => {
                let s = if code == "0" { State::Done } else { State::Failed };
                self.state = Some(s.style().label.into());
            }
            (Some("777"), Some("notify"), title, body) => {
                if let Some(t) = title.map(|t| t.strip_prefix("T3: ").unwrap_or(t)).filter(|t| !t.is_empty()) {
                    self.title = Some(t.to_string());
                }
                self.state = Some(State::NeedsYou.style().label.into());
                self.detail = body.map(String::from).filter(|b| !b.is_empty());
            }
            _ => {}
        }
    }

    fn draw(&self, key: &str, status: &str) -> String {
        let mut out = String::from("\x1b[H\x1b[2J\x1b[?25l\n");
        out += &format!("  {}\n", c(BOLD, self.title.as_deref().unwrap_or("T3 thread")));
        let state =
            [self.state.as_deref(), self.detail.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        if !state.is_empty() {
            out += &format!("  {state}\n");
        }
        out += &format!("\n  {}\n", c(DIM, &format!("{key} · {status}")));
        out += &format!("  {}\n", c(DIM, "this pane is the thread's inbox entry; Zellij's next-attention jumps to it"));
        out
    }
}

pub fn notify_pane(a: NotifyArgs) -> crate::api::R<()> {
    let key: ThreadKey = a.key.parse().map_err(|e| crate::api::T3Error::Local(format!("{}: {e:?}", a.key)))?;
    let guard = Guard::new();
    let socket = a.socket.unwrap_or_else(t3code_nvim_daemon::config::socket_path);
    let mut opts = ConnectOpts::new(socket, Role::Pane);
    opts.spawn = None; // the inbox pane brings the daemon back
    opts.key = Some(key.clone());
    opts.zellij = zellij_here();
    let ks = key.to_string();
    let mut card = Card::default();
    let mut drawn = String::new();
    let redraw = |card: &Card, status: &str, drawn: &mut String| {
        let s = card.draw(&ks, status);
        if s != *drawn {
            guard.write(&s);
            *drawn = s;
        }
    };
    loop {
        let mut conn = connect(&opts, &guard, |e| {
            redraw(&card, if e == UPDATED { e } else { "waiting for the t3code-nvim daemon…" }, &mut drawn)
        });
        redraw(&card, "connected", &mut drawn);
        while !conn.is_closed() {
            guard.check();
            let Some(f) = conn.next_event(Duration::from_millis(500)) else { continue };
            let Frame::Notification { method, params: Some(p) } = &f else { continue };
            if method != "osc" {
                continue;
            }
            let Some(data) = p.get("data").and_then(|d| d.as_str()) else { continue };
            // the escape first, as is: Zellij reads it; then the card (which clears the screen)
            guard.write(data);
            card.learn(data);
            drawn.clear();
            redraw(&card, "connected", &mut drawn);
        }
        redraw(&card, "reconnecting…", &mut drawn);
    }
}

// ── inbox-pane ──────────────────────────────────────────────────────────────

/// The rows the home pane lists: threads that want attention or are working, not snoozed.
pub fn inbox_lines(rows: &BTreeMap<String, serde_json::Value>, now: chrono::DateTime<chrono::Utc>) -> Vec<String> {
    let mut shown: Vec<(&str, usize, &serde_json::Value)> = rows
        .values()
        .filter_map(|r| {
            let st = r.get("state").and_then(|s| s.as_str()).unwrap_or("idle");
            let state = State::parse(st)?;
            let wanted = matches!(
                state,
                State::NeedsYou | State::Limited | State::Failed | State::Done | State::Running | State::Waiting
            );
            let obj = r.as_object()?;
            let snoozed = t3code_nvim_model::list::is_snoozed(obj, now) && state != State::NeedsYou;
            (wanted && !snoozed).then_some((st, state.order(), r))
        })
        .collect();
    let at = |r: &serde_json::Value| r.get("updatedAt").and_then(|u| u.as_str()).unwrap_or("").to_string();
    shown.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| at(b.2).cmp(&at(a.2))));
    shown
        .into_iter()
        .map(|(st, _, r)| {
            let s = style(st);
            let title = one_line(r.get("title").and_then(|t| t.as_str()).unwrap_or("untitled"), 60);
            let local = r.get("env_local").and_then(|l| l.as_bool()).unwrap_or(true);
            let machine = if local {
                String::new()
            } else {
                format!("{}: ", r.get("env_label").and_then(|l| l.as_str()).unwrap_or(""))
            };
            let when = t3code_nvim_model::time::ago(r.get("updatedAt").and_then(|u| u.as_str()), now);
            format!("  {} {}{}  {}", c(s.col, s.glyph), machine, title, c(DIM, &format!("{} · {when}", s.label)))
        })
        .collect()
}

fn row_key(r: &serde_json::Value) -> Option<String> {
    Some(format!("{}:{}", r.get("env")?.as_str()?, r.get("threadId")?.as_str()?))
}

pub fn inbox_pane(a: InboxArgs) -> crate::api::R<()> {
    let guard = Guard::new();
    let socket = a.socket.unwrap_or_else(t3code_nvim_daemon::config::socket_path);
    let mut opts = ConnectOpts::new(socket, Role::Inbox);
    opts.zellij = zellij_here();
    let mut rows: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    let mut drawn = String::new();
    let mut note = String::new();
    let draw = |rows: &BTreeMap<String, serde_json::Value>, status: &str, note: &str, drawn: &mut String| {
        let lines = inbox_lines(rows, chrono::Utc::now());
        let mut out = format!("\x1b[H\x1b[2J\x1b[?25l\n  {}  {}\n\n", c(BOLD, "T3 inbox"), c(DIM, status));
        if lines.is_empty() {
            out += &format!("  {}\n", c(DIM, "nothing needs you"));
        }
        for l in lines {
            out += &l;
            out.push('\n');
        }
        if !note.is_empty() {
            out += &format!("\n  {}\n", c("38;5;160", note));
        }
        out += &format!(
            "\n  {}\n",
            c(DIM, "each thread below this pane is an inbox entry: Zellij's go-to-next-attention jumps to it and back to the T3 tab")
        );
        if out != *drawn {
            guard.write(&out);
            *drawn = out;
        }
    };
    loop {
        let mut conn = connect(&opts, &guard, |e| {
            let status =
                if e == UPDATED { e.to_string() } else { format!("waiting for the t3code-nvim daemon… ({e})") };
            draw(&rows, &status, "", &mut drawn)
        });
        rows.clear();
        if let Err(e) = conn.call("list.sub", serde_json::json!({"all": false}), Duration::from_secs(30)) {
            note = e.to_string();
        }
        let mut last_tick = Instant::now();
        draw(&rows, "connected", &note, &mut drawn);
        while !conn.is_closed() {
            guard.check();
            if let Some(Frame::Notification { method, params: Some(p) }) = conn.next_event(Duration::from_millis(1000))
            {
                match method.as_str() {
                    "threads" => {
                        if let Some(full) = p.get("full").and_then(|f| f.as_array()) {
                            rows = full.iter().filter_map(|r| Some((row_key(r)?, r.clone()))).collect();
                        }
                        for r in p.get("upsert").and_then(|f| f.as_array()).into_iter().flatten() {
                            if let Some(k) = row_key(r) {
                                rows.insert(k, r.clone());
                            }
                        }
                        for k in p.get("remove").and_then(|f| f.as_array()).into_iter().flatten() {
                            if let Some(k) = k.as_str() {
                                rows.remove(k);
                            }
                        }
                        note.clear();
                    }
                    "error" => note = p.get("msg").and_then(|m| m.as_str()).unwrap_or("").to_string(),
                    "reset" => {
                        // we fell behind: subscribe again
                        let _ = conn.call("list.sub", serde_json::json!({"all": false}), Duration::from_secs(30));
                    }
                    _ => {}
                }
            }
            if last_tick.elapsed() >= Duration::from_secs(30) {
                last_tick = Instant::now();
                drawn.clear(); // the "5m ago"s move on
            }
            draw(&rows, "connected", &note, &mut drawn);
        }
        draw(&rows, "reconnecting…", &note, &mut drawn);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_another_build_is_re_run() {
        let exe = std::env::current_exe().unwrap();
        let exe = exe.to_str().unwrap();
        let v = |s: &'static str| move |_: &str| Some(s.to_string());
        assert_eq!(upgrade_target(Some(exe), "1+1", v("1+2")).as_deref(), Some(exe));
        assert_eq!(upgrade_target(Some(exe), "1+1", v("1+1")), None, "the same build: it would spin");
        assert_eq!(upgrade_target(None, "1+1", v("1+2")), None);
        assert_eq!(upgrade_target(Some("/no/such/t3code-nvim"), "1+1", v("1+2")), None);
        assert_eq!(upgrade_target(Some(exe), "1+1", |_| None), None);
    }

    #[test]
    fn the_card_follows_the_escapes() {
        let mut c = Card::default();
        c.learn("\x1b]133;A\x07");
        assert_eq!(c, Card::default());
        c.learn("\x1b]133;E;t3: Fix it\x07");
        assert_eq!((c.title.as_deref(), c.state.as_deref()), (Some("Fix it"), Some("working")));
        c.learn("\x1b]777;notify;T3: Fix it;reply ready\x07");
        assert_eq!((c.state.as_deref(), c.detail.as_deref()), (Some("needs you"), Some("reply ready")));
        c.learn("\x1b]133;D;1\x07");
        assert_eq!(c.state.as_deref(), Some("failed"));
        assert!(c.draw("e:t", "connected").contains("Fix it"));
    }

    #[test]
    fn the_inbox_lists_what_wants_attention() {
        let now = chrono::Utc::now();
        let iso = |s: i64| (now - chrono::Duration::seconds(s)).to_rfc3339();
        let mut rows = BTreeMap::new();
        for (k, st, title, at, extra) in [
            ("e:a", "idle", "quiet", 10, json!({})),
            ("e:b", "running", "busy", 10, json!({})),
            ("e:c", "needs_you", "asks", 20, json!({})),
            ("e:d", "done", "snoozed", 5, json!({"snoozedUntil": (now + chrono::Duration::hours(1)).to_rfc3339()})),
            ("e:e", "failed", "broke", 30, json!({"env_local": false, "env_label": "box"})),
        ] {
            let mut r = json!({"env": "e", "threadId": &k[2..], "state": st, "title": title, "updatedAt": iso(at)});
            r.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            rows.insert(k.to_string(), r);
        }
        let ansi = regex::Regex::new("\x1b\\[[0-9;]*m").unwrap();
        let lines: Vec<String> = inbox_lines(&rows, now).iter().map(|l| ansi.replace_all(l, "").into_owned()).collect();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0].contains("asks") && lines[1].contains("box: broke") && lines[2].contains("busy"), "{lines:?}");
    }
}

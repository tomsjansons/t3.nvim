//! `t3code-nvim restart`: pick up a rebuilt binary without a terminal (an agent, a script).
//!
//! `up --fresh` is for a human at a terminal: it may open a sign-in page and ends by `exec`ing an
//! interactive `zellij attach`. `restart` does the same upgrade with no TTY and never blocks:
//! 1. rewrite the layout (as `up` does);
//! 2. hand the daemon over to this build, through the usual path: a newer client asks the older
//!    daemon to finish in-flight sends and make way ([`connect_or_spawn`]);
//! 3. recreate the `t3` session in the background with the new layout, unless a client is
//!    attached to it: killing it would throw that person out of their terminal, so it is left
//!    running (its Neovim and inbox pane ask to be restarted) unless `--force` is given.
//!
//! Nothing running is a no-op. Run inside the session it refuses, as `up --fresh` does, and a
//! sign-in that would need the browser is an error telling you to run `login` / `up` yourself.
use crate::api::*;
use crate::up::{check_zellij, write_layout};
use crate::util::*;
use crate::zellij::*;
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;
use t3code_nvim_daemon::{connect_or_spawn, ClientError, ConnectOpts};
use t3code_nvim_proto::request::Role;
use t3code_nvim_proto::ErrorKind;

#[derive(clap::Args, Default)]
pub struct RestartArgs {
    /// recreate the session even when clients are attached (they are disconnected; `t3code-nvim
    /// up` reattaches)
    #[arg(long)]
    pub force: bool,
}

/// What became of the daemon.
#[derive(Debug, PartialEq)]
pub enum DaemonOutcome {
    /// None was listening.
    NotRunning,
    /// It already runs this build.
    Current { pid: u32 },
    /// An older one made way for this build.
    Replaced { pid: u32, version: String },
    /// It runs a newer build than this binary (left alone).
    Newer { version: String },
}

/// What to do with the session.
#[derive(Debug, PartialEq)]
pub enum SessionStep {
    /// There is no (running) session: leave it to `up`.
    Absent,
    /// Kill it and create it again in the background with the new layout.
    Recreate,
    /// Clients are attached (`None`: we couldn't tell): leave it running.
    Keep(Option<usize>),
}

/// The session decision: recreate a running session nobody is attached to (or with `--force`).
pub fn session_step(running: bool, clients: Option<usize>, force: bool) -> SessionStep {
    match (running, clients) {
        (false, _) => SessionStep::Absent,
        _ if force => SessionStep::Recreate,
        (true, Some(0)) => SessionStep::Recreate,
        (true, c) => SessionStep::Keep(c),
    }
}

/// `zellij list-sessions --no-formatting`: whether `name` is listed and running (not an exited,
/// resurrectable one).
pub fn session_running(list: &str, name: &str) -> bool {
    list.lines().any(|l| l.split_whitespace().next() == Some(name) && !l.contains("EXITED"))
}

/// `zellij --session <s> action list-clients`: the number of attached clients, `None` when the
/// output isn't the table (the call failed).
pub fn attached_clients(out: &str) -> Option<usize> {
    let mut lines = out.lines();
    if !lines.next()?.trim_start().starts_with("CLIENT_ID") {
        return None;
    }
    Some(lines.filter(|l| l.trim_start().starts_with(|c: char| c.is_ascii_digit())).count())
}

/// Ask a running daemon to make way for this build (the upgrade path every client takes).
fn hand_over(socket: &Path) -> R<DaemonOutcome> {
    if std::os::unix::net::UnixStream::connect(socket).is_err() {
        return Ok(DaemonOutcome::NotRunning);
    }
    let fail = |e: ClientError| T3Error::Local(format!("daemon: {e}"));
    let opts = ConnectOpts::new(socket, Role::Cli);
    // first just look: a probe that never replaces or spawns
    let mut probe = opts.clone();
    probe.spawn = None;
    match connect_or_spawn(&probe) {
        Ok(mut c) => return Ok(DaemonOutcome::Current { pid: status(&mut c).1 }),
        Err(ClientError::Outdated { daemon, .. }) => return Ok(DaemonOutcome::Newer { version: daemon }),
        // an older build: replace it below
        Err(ClientError::Proto(e)) if e.kind == ErrorKind::Version => {}
        Err(e) => return Err(fail(e)),
    }
    if opts.spawn.is_none() {
        return err("daemon: can't find this t3code-nvim executable to start a new daemon with");
    }
    let mut c = connect_or_spawn(&opts).map_err(fail)?;
    let (version, pid) = status(&mut c);
    Ok(DaemonOutcome::Replaced { pid, version })
}

fn status(c: &mut t3code_nvim_daemon::Conn) -> (String, u32) {
    let s = c.call("status", Value::Null, Duration::from_secs(5)).unwrap_or_default();
    let version = s.get("version").and_then(|v| v.as_str()).unwrap_or("?").to_string();
    (version, s.get("pid").and_then(|v| v.as_u64()).unwrap_or(0) as u32)
}

/// Fail (rather than open a browser) when T3 wants a sign-in. Asks the server the daemon uses,
/// with its token.
fn check_signed_in() -> R<()> {
    let cfg = t3code_nvim_daemon::DaemonConfig::from_env(None);
    let factory = t3code_nvim_daemon::Factory { server_url: cfg.server_url, token_file: cfg.token_file };
    match factory.client().and_then(|api| api.tool("t3_environment_links", serde_json::json!({}))) {
        Ok(_) => Ok(()),
        Err(T3Error::NeedLogin(m)) => err(format!(
            "{m}\nt3code-nvim restart doesn't sign in (that needs your browser): run `t3code-nvim login` or `t3code-nvim up` yourself, then restart again"
        )),
        Err(e) => {
            // the T3 server may just be down: the session's panes say so themselves
            eprintln!("t3code-nvim: warning: couldn't reach T3 ({e}); restarting anyway");
            Ok(())
        }
    }
}

pub fn cmd_restart(a: RestartArgs) -> R<()> {
    let sess = session();
    if in_zellij() && std::env::var("ZELLIJ_SESSION_NAME").ok().as_deref() == Some(sess.as_str()) {
        return err(format!(
            "`t3code-nvim restart` would restart the session it runs in: run it from outside Zellij (or another session than {sess})"
        ));
    }
    let layout = write_layout()?;
    let socket = t3code_nvim_daemon::config::socket_path();
    let daemon_up = std::os::unix::net::UnixStream::connect(&socket).is_ok();
    let running = session_running(&zj(&["list-sessions", "--no-formatting"]), &sess);
    if !daemon_up && !running {
        println!(
            "t3code-nvim restart: nothing to restart (no daemon on {}, no Zellij session {sess})",
            socket.display()
        );
        println!("  layout:  wrote {}", layout.display());
        println!("  start it with `t3code-nvim up`");
        return Ok(());
    }
    check_signed_in()?;
    let clients = if running { attached_clients(&zj(&["--session", &sess, "action", "list-clients"])) } else { None };
    let step = session_step(running, clients, a.force);
    if step == SessionStep::Recreate {
        check_zellij()?;
        if which("nvim").is_none() {
            return err("the t3 session needs Neovim (nvim) on PATH");
        }
        // the session goes first, so its clients don't each meet the new daemon on the way out
        zj(&["kill-session", &sess]);
        zj(&["delete-session", &sess, "--force"]);
    }
    let daemon = hand_over(&socket)?;
    if step == SessionStep::Recreate {
        let layout_s = layout.to_string_lossy().into_owned();
        let st = Command::new("zellij")
            .args(["attach", "--create-background", &sess, "options", "--default-layout", &layout_s])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()
            .map_err(|e| T3Error::Local(format!("zellij: {e}")))?;
        if !st.success() || !session_running(&zj(&["list-sessions", "--no-formatting"]), &sess) {
            return err(format!("couldn't recreate the Zellij session {sess} (zellij attach --create-background {sess} failed); run `t3code-nvim up`"));
        }
    }
    print!("{}", summary(&daemon, &step, &sess, &layout.to_string_lossy()));
    Ok(())
}

/// The report: one line each for the daemon, the session and the layout.
pub fn summary(daemon: &DaemonOutcome, step: &SessionStep, sess: &str, layout: &str) -> String {
    let d = match daemon {
        DaemonOutcome::NotRunning => "none was running (the session's panes start one)".to_string(),
        DaemonOutcome::Current { pid } => format!("already runs this build (pid {pid}); left running"),
        DaemonOutcome::Replaced { pid, version } => {
            format!("restarted: the old one made way for {version} (pid {pid})")
        }
        DaemonOutcome::Newer { version } => format!("runs a newer build ({version}) than this binary; left running"),
    };
    let s = match step {
        SessionStep::Absent => format!("no Zellij session {sess}; `t3code-nvim up` starts one"),
        SessionStep::Recreate => {
            format!("{sess} recreated in the background with the new layout (`t3code-nvim up` attaches)")
        }
        SessionStep::Keep(n) => {
            let who = match n {
                Some(1) => "a client is attached".to_string(),
                Some(n) => format!("{n} clients are attached"),
                None => "couldn't tell whether clients are attached".to_string(),
            };
            format!(
                "{sess} left running: {who}. Its Neovim and inbox pane ask to be restarted; detach and run `t3code-nvim restart` again, or `t3code-nvim restart --force` (disconnects them)"
            )
        }
    };
    format!("t3code-nvim restart:\n  daemon:  {d}\n  session: {s}\n  layout:  wrote {layout}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unattended_session_is_recreated_unless_forced() {
        assert_eq!(session_step(false, None, false), SessionStep::Absent);
        assert_eq!(session_step(false, None, true), SessionStep::Absent);
        assert_eq!(session_step(true, Some(0), false), SessionStep::Recreate);
        assert_eq!(session_step(true, Some(2), false), SessionStep::Keep(Some(2)));
        assert_eq!(session_step(true, None, false), SessionStep::Keep(None));
        assert_eq!(session_step(true, Some(2), true), SessionStep::Recreate);
        assert_eq!(session_step(true, None, true), SessionStep::Recreate);
    }

    #[test]
    fn clients_are_counted_from_the_table() {
        assert_eq!(attached_clients("CLIENT_ID  ZELLIJ_PANE_ID RUNNING_COMMAND\n"), Some(0));
        assert_eq!(attached_clients("CLIENT_ID  ZELLIJ_PANE_ID RUNNING_COMMAND"), Some(0));
        let two = "CLIENT_ID  ZELLIJ_PANE_ID RUNNING_COMMAND\n2          terminal_0     nvim\n3          terminal_0     nvim     \n";
        assert_eq!(attached_clients(two), Some(2));
        assert_eq!(attached_clients(""), None);
        assert_eq!(attached_clients("Session \"t3\" not found."), None);
    }

    #[test]
    fn exited_sessions_are_not_running() {
        let list = "quiet-cactus [Created 3days ago] \nt3 [Created 2m ago] (current)\nt3-old [Created 1h ago] (EXITED - attach to resurrect)\n";
        assert!(session_running(list, "t3"));
        assert!(session_running(list, "quiet-cactus"));
        assert!(!session_running(list, "t3-old"));
        assert!(!session_running(list, "t"));
        assert!(!session_running("", "t3"));
    }

    #[test]
    fn the_summary_says_what_happened() {
        let s = summary(
            &DaemonOutcome::Replaced { pid: 42, version: "0.1.0+9".into() },
            &SessionStep::Recreate,
            "t3",
            "/l/t3.kdl",
        );
        assert!(s.contains("daemon:  restarted") && s.contains("0.1.0+9 (pid 42)"), "{s}");
        assert!(s.contains("session: t3 recreated in the background"), "{s}");
        assert!(s.contains("layout:  wrote /l/t3.kdl"), "{s}");
        let s = summary(&DaemonOutcome::Current { pid: 7 }, &SessionStep::Keep(Some(1)), "t3", "/l");
        assert!(s.contains("already runs this build (pid 7)"), "{s}");
        assert!(s.contains("t3 left running: a client is attached") && s.contains("--force"), "{s}");
        let s = summary(&DaemonOutcome::NotRunning, &SessionStep::Absent, "t3", "/l");
        assert!(s.contains("none was running") && s.contains("no Zellij session t3"), "{s}");
    }
}

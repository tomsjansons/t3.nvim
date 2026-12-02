//! End to end with the built binary: `t3code-nvim serve` (foreground and detached) and `t3code-nvim ctl`
//! against FakeMcp, every path in a temp dir (`T3CODE_NVIM_*` overrides).
#[path = "../../t3code-nvim-daemon/tests/common/mod.rs"]
mod common;

use common::*;
use serde_json::{json, Value};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Barrier};
use std::time::Duration;
use t3code_nvim_daemon::{connect_or_spawn, ConnectOpts, SpawnCmd};
use t3code_nvim_model::Get;
use t3code_nvim_proto::request::Role;

const T: Duration = Duration::from_secs(10);

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_t3code-nvim")
}

/// The version the binary says hello with.
fn bin_version() -> String {
    let out = Command::new(bin()).args(["serve", "--print-version"]).output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn opts(fx: &Fixture, extra: &[(&str, &str)]) -> ConnectOpts {
    let mut o = ConnectOpts::new(fx.socket(), Role::Cli);
    o.version = bin_version();
    let mut env: Vec<(std::ffi::OsString, std::ffi::OsString)> =
        fx.env().into_iter().map(|(k, v)| (k.into(), v.into())).collect();
    env.extend(extra.iter().map(|(k, v)| (k.into(), v.into())));
    o.spawn = Some(SpawnCmd {
        program: bin().into(),
        args: vec!["serve".into(), "--detach".into(), "--socket".into(), fx.socket().into()],
        env,
    });
    o
}

/// `t3code-nvim serve --foreground`, stderr to `log`; returns once it accepts connections.
fn foreground(fx: &Fixture, extra: &[(&str, &str)], log: &Path) -> Child {
    let mut c = Command::new(bin());
    c.args(["serve", "--foreground", "--socket"]).arg(fx.socket());
    c.envs(fx.env()).envs(extra.iter().copied());
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(std::fs::File::create(log).unwrap());
    let child = c.spawn().unwrap();
    wait_for(10.0, "the daemon's socket", || std::os::unix::net::UnixStream::connect(fx.socket()).is_ok());
    child
}

fn alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// Field `n` (1-based) of `/proc/<pid>/stat`.
fn stat_field(pid: u32, n: usize) -> i64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let after = &s[s.rfind(')').unwrap() + 2..];
    after.split_whitespace().nth(n - 3).unwrap().parse().unwrap()
}

fn shutdown(fx: &Fixture, o: &ConnectOpts) {
    let mut o = o.clone();
    o.spawn = None;
    if let Ok(mut c) = connect_or_spawn(&o) {
        let _ = c.call("shutdown", json!({"graceful": true}), T);
        c.wait_closed(T);
    }
    wait_for(10.0, "the socket to go", || !fx.socket().exists());
}

#[test]
fn concurrent_spawns_start_one_detached_daemon() {
    let fx = Fixture::new(vec![row("t1", "completed", "r1")]);
    let o = opts(&fx, &[("ZELLIJ_SESSION_NAME", "someone-elses"), ("ZELLIJ", "0")]);
    let gate = Arc::new(Barrier::new(3));
    let racers: Vec<_> = (0..3)
        .map(|_| {
            let (o, gate) = (o.clone(), gate.clone());
            std::thread::spawn(move || {
                gate.wait();
                let mut c = connect_or_spawn(&o).expect("connect");
                c.call("status", json!({}), T).unwrap().i("pid")
            })
        })
        .collect();
    let pids: Vec<i64> = racers.into_iter().map(|t| t.join().unwrap()).collect();
    assert!(pids.windows(2).all(|w| w[0] == w[1]), "one daemon: {pids:?}");
    let pid = pids[0] as u32;
    let log = read(&fx.cache().join("daemon.log"));
    assert_eq!(log.matches("t3code-nvim daemon").count(), 1, "the losers left quietly:\n{log}");
    // detached: its own session, no Zellij environment, stdio away from us
    assert_ne!(stat_field(pid, 6), stat_field(std::process::id(), 6), "a session of its own");
    let environ = std::fs::read(format!("/proc/{pid}/environ")).unwrap();
    assert!(!String::from_utf8_lossy(&environ).contains("ZELLIJ"), "spawned without ZELLIJ*");
    assert!(String::from_utf8_lossy(&environ).contains("T3CODE_NVIM_CACHE_DIR"));
    shutdown(&fx, &o);
    wait_for(10.0, "the daemon to exit", || !alive(pid));
}

#[test]
fn a_version_mismatch_replaces_the_daemon() {
    let fx = Fixture::new(vec![]);
    let mut old = foreground(&fx, &[("T3CODE_NVIM_SERVE_VERSION", "0.0.0-old")], &fx.path("old.log"));
    let o = opts(&fx, &[]);
    let c = connect_or_spawn(&o).expect("connect after replacing");
    let w = c.welcome.clone().unwrap();
    assert_eq!(w.version, bin_version());
    assert_ne!(w.pid, old.id());
    let st = old.wait().unwrap();
    assert!(st.success(), "the old daemon shut down cleanly: {st:?}");
    assert!(read(&fx.path("old.log")).contains("shutting down"));
    drop(c);
    shutdown(&fx, &o);
}

#[test]
fn kill_and_restart_restores_the_baseline() {
    let fx = Fixture::new(vec![row("t1", "running", "r1"), row("t2", "running", "r1")]);
    let log1 = fx.path("1.log");
    let mut d = foreground(&fx, &[], &log1);
    wait_for(10.0, "turn starts", || read(&log1).matches("TurnStart").count() == 2);
    fx.world(|w| w.set_status("t1", "completed", "r1"));
    wait_for(10.0, "t1's turn end", || read(&log1).contains("inbox signal L:t1 TurnEnd"));
    wait_for(10.0, "the baseline", || {
        let b: t3code_nvim_signals::Baseline =
            serde_json::from_str(&read(&fx.cache().join("signals.json"))).unwrap_or_default();
        b.threads.iter().any(|(k, e)| k.thread() == "t1" && e.snapshot.state != t3code_nvim_model::State::Running)
    });
    d.kill().unwrap(); // SIGKILL: nothing more is persisted, the socket file stays
    d.wait().unwrap();
    assert!(fx.socket().exists());

    fx.world(|w| w.set_status("t2", "failed", "r1"));
    let log2 = fx.path("2.log");
    let mut d = foreground(&fx, &[], &log2);
    let lists = fx.fake.calls_of("t3_thread_list").len();
    // t2's notifier pane reconnects (the real `t3code-nvim notify-pane`) and writes the failure
    let out = fx.path("pane.out");
    let mut pane = Command::new(bin())
        .args(["notify-pane", "L:t2", "--socket"])
        .arg(fx.socket())
        .envs(fx.env())
        .env_remove("ZELLIJ_PANE_ID")
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&out).unwrap())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(10.0, "t2's failure", || read(&out).contains("\x1b]133;D;1\x07"));
    wait_for(10.0, "two more polls", || fx.fake.calls_of("t3_thread_list").len() >= lists + 2);
    let l2 = read(&log2);
    assert!(!l2.contains("inbox signal L:t1"), "nothing repeated for t1:\n{l2}");
    assert_eq!(read(&out).matches("\x1b]133;D;").count(), 1, "once");
    assert!(!l2.contains("inbox track"), "its old pane came back:\n{l2}");
    unsafe { libc::kill(pane.id() as i32, libc::SIGHUP) };
    assert!(!pane.wait().unwrap().success(), "SIGHUP ends it");
    unsafe { libc::kill(d.id() as i32, libc::SIGTERM) };
    assert!(d.wait().unwrap().success());
}

#[test]
fn sigterm_shuts_down_gracefully() {
    let fx = Fixture::new(vec![row("t1", "completed", "r1")]);
    let log = fx.path("d.log");
    let mut d = foreground(&fx, &[], &log);
    let mut o = opts(&fx, &[]);
    o.spawn = None;
    let mut c = connect_or_spawn(&o).unwrap();
    c.call("list.sub", json!({}), T).unwrap();
    unsafe { libc::kill(d.id() as i32, libc::SIGTERM) };
    assert!(c.wait_closed(T), "clients are hung up on");
    assert!(d.wait().unwrap().success());
    assert!(!fx.socket().exists(), "the socket is removed");
    assert!(fx.cache().join("signals.json").exists(), "the baseline is saved");
    let l = read(&log);
    assert!(l.contains("shutting down") && l.contains("stopped"), "{l}");
}

#[test]
fn ctl_spawns_calls_and_follows() {
    let fx = Fixture::new(vec![row("t1", "completed", "r1")]);
    let ctl = |args: &[&str]| -> (bool, String) {
        let out = Command::new(bin()).arg("ctl").args(args).envs(fx.env()).stdin(Stdio::null()).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let (ok, out) = ctl(&["status"]);
    assert!(ok, "{out}");
    let st: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(st.st("version"), bin_version());
    let (ok, out) = ctl(&["list.sub", "{}", "--follow", "--for", "3"]);
    assert!(ok);
    let mut lines = out.lines();
    assert_eq!(lines.next(), Some("{}"), "the reply first: {out}");
    let events: Vec<Value> = lines.filter_map(|l| serde_json::from_str(l).ok()).collect();
    assert!(events.iter().any(|e| e.st("method") == "threads" && e["params"].to_string().contains("\"t1\"")), "{out}");
    let (ok, _) = ctl(&["no.such.method"]);
    assert!(!ok, "errors exit non-zero");
    let (ok, out) = ctl(&["shutdown", r#"{"graceful": true}"#]);
    assert!(ok, "{out}");
    wait_for(10.0, "the socket to go", || !fx.socket().exists());
}

#[test]
fn an_older_client_does_not_replace_a_newer_daemon() {
    let fx = Fixture::new(vec![]);
    let newer = format!("{}+{}", "99.0.0", u64::MAX / 2);
    let mut d = foreground(&fx, &[("T3CODE_NVIM_SERVE_VERSION", newer.as_str())], &fx.path("d.log"));
    let o = opts(&fx, &[]);
    match connect_or_spawn(&o) {
        Err(t3code_nvim_daemon::ClientError::Outdated { daemon, exe }) => {
            assert_eq!(daemon, newer);
            assert_eq!(exe.as_deref(), Some(bin()), "it says what it runs");
        }
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("connected"),
    }
    assert!(d.try_wait().unwrap().is_none(), "the newer daemon keeps running");
    unsafe { libc::kill(d.id() as i32, libc::SIGTERM) };
    assert!(d.wait().unwrap().success());
}

#[test]
fn test_overrides_need_t3code_nvim_test() {
    let fx = Fixture::new(vec![]);
    let mut d =
        foreground(&fx, &[("T3CODE_NVIM_SERVE_VERSION", "0.0.0-old"), ("T3CODE_NVIM_TEST", "0")], &fx.path("d.log"));
    let mut o = opts(&fx, &[]);
    o.spawn = None;
    let c = connect_or_spawn(&o).expect("the override was ignored: versions match");
    assert_eq!(c.welcome.clone().unwrap().version, bin_version());
    drop(c);
    unsafe { libc::kill(d.id() as i32, libc::SIGTERM) };
    assert!(d.wait().unwrap().success());
}

/// `t3code-nvim notify-pane` from `exe`, its terminal output to `out`.
fn notify_pane(fx: &Fixture, exe: &Path, out: &Path) -> Child {
    Command::new(exe)
        .args(["notify-pane", "L:t1", "--socket"])
        .arg(fx.socket())
        .envs(fx.env())
        .env_remove("ZELLIJ_PANE_ID")
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(out).unwrap())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
fn a_pane_facing_a_newer_daemon_of_its_own_binary_waits_instead_of_spinning() {
    let fx = Fixture::new(vec![row("t1", "running", "r1")]);
    let newer = format!("{}+{}", "99.0.0", u64::MAX / 2);
    let mut d = foreground(&fx, &[("T3CODE_NVIM_SERVE_VERSION", newer.as_str())], &fx.path("d.log"));
    let out = fx.path("pane.out");
    let mut pane = notify_pane(&fx, Path::new(bin()), &out);
    wait_for(10.0, "the update note", || read(&out).contains("t3code-nvim was updated: run `t3code-nvim up --fresh`"));
    std::thread::sleep(Duration::from_secs(3));
    assert!(pane.try_wait().unwrap().is_none(), "still running");
    assert!(read(&out).matches("\x1b[H\x1b[2J").count() <= 2, "no re-exec loop: {:?}", read(&out));
    unsafe { libc::kill(pane.id() as i32, libc::SIGHUP) };
    pane.wait().unwrap();
    unsafe { libc::kill(d.id() as i32, libc::SIGTERM) };
    assert!(d.wait().unwrap().success());
}

#[test]
fn an_older_pane_becomes_the_daemons_binary() {
    let fx = Fixture::new(vec![row("t1", "running", "r1")]);
    let mut d = foreground(&fx, &[], &fx.path("d.log"));
    // an older build of t3code-nvim, elsewhere
    let old = fx.path("old-t3code-nvim");
    std::fs::copy(bin(), &old).unwrap();
    let f = std::fs::File::options().write(true).open(&old).unwrap();
    f.set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000)).unwrap();
    drop(f);
    let out = fx.path("pane.out");
    let mut pane = notify_pane(&fx, &old, &out);
    let me = std::fs::canonicalize(bin()).unwrap();
    wait_for(10.0, "the re-exec", || std::fs::read_link(format!("/proc/{}/exe", pane.id())).ok().as_ref() == Some(&me));
    wait_for(10.0, "the pane to connect", || read(&out).contains("connected"));
    unsafe { libc::kill(pane.id() as i32, libc::SIGHUP) };
    pane.wait().unwrap();
    unsafe { libc::kill(d.id() as i32, libc::SIGTERM) };
    assert!(d.wait().unwrap().success());
}

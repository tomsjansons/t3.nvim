//! `t3code-nvim term` (a thread's shell, run by a session's wrapper) and `t3code-nvim term-session` (open,
//! switch to, or prune a thread's Zellij session). See `t3code-nvim-term` for the pieces.
//!
//! Both read T3 only (`t3_environment_links`, `t3_thread_read`, `t3_project_list`), directly
//! over MCP with t3code-nvim's token (`T3CODE_NVIM_SERVER_URL` / `T3CODE_NVIM_TOKEN_FILE` honoured), so they work with
//! or without a daemon. The wrapper passes everything `t3code-nvim term` needs, so a new pane asks T3
//! nothing.
use crate::api::{T3ApiExt, T3Error, R};
use serde_json::json;
use std::os::unix::process::CommandExt;
use t3code_nvim_daemon::DaemonConfig;
use t3code_nvim_model::{obj, Env, Get, ThreadKey};
use t3code_nvim_term::prune::{decide, Seen};
use t3code_nvim_term::{pick, Backends, LocalBackend, Open, OpenMode, SshBackend, TermHost, TermTarget};

#[derive(clap::Args)]
pub struct TermArgs {
    /// the thread, `<env>:<thread>`
    #[arg(long)]
    key: String,
    /// its machine's label (without it, the machine and cwd are read from T3)
    #[arg(long)]
    machine: Option<String>,
    /// the machine is this one
    #[arg(long, requires = "machine")]
    local: bool,
    /// where the shell starts (the thread's worktree, else its project root)
    #[arg(long, requires = "machine")]
    cwd: Option<String>,
    /// print the command instead of running it
    #[arg(long)]
    print: bool,
}

#[derive(clap::Args)]
pub struct TermSessionArgs {
    /// the thread: `<env>:<thread>`, or a thread id (with --env, or found on any machine)
    #[arg(required_unless_present = "prune")]
    thread: Option<String>,
    /// the thread's environment id
    #[arg(long)]
    env: Option<String>,
    /// kill the sessions whose threads the lifecycle policy says are done
    #[arg(long, conflicts_with = "thread")]
    prune: bool,
    /// with --prune: say what would be killed, kill nothing
    #[arg(long, requires = "prune")]
    dry_run: bool,
    /// create it in the background and print its name, without attaching or switching
    #[arg(long, conflicts_with = "prune")]
    no_attach: bool,
}

fn local(e: impl std::fmt::Display) -> T3Error {
    T3Error::Local(e.to_string())
}

fn client(cfg: &DaemonConfig) -> R<t3code_nvim_mcp::T3> {
    t3code_nvim_daemon::Factory { server_url: cfg.server_url.clone(), token_file: cfg.token_file.clone() }.client()
}

/// The thread's machine, directory and title, from T3.
fn resolve(api: &t3code_nvim_mcp::T3, envs: &[Env], key: &ThreadKey) -> R<TermTarget> {
    let env = envs
        .iter()
        .find(|e| e.id == key.env())
        .cloned()
        .ok_or_else(|| local(format!("no machine {} is linked", key.env())))?;
    let d = api.tool(
        "t3_thread_read",
        json!({"environmentId": key.env(), "threadId": key.thread(), "view": "activity", "afterPosition": 0, "limit": 1, "maxCharsPerItem": 400}),
    )?;
    let thread = obj(d.get("thread").cloned().unwrap_or_default());
    let root = match thread.s("projectId") {
        Some(pid) => {
            let eid = if env.local { None } else { Some(env.id.as_str()) };
            api.projects(eid)
                .ok()
                .and_then(|ps| ps.into_iter().find(|p| p.s("id") == Some(pid)))
                .and_then(|p| p.s("workspaceRoot").map(String::from))
        }
        None => None,
    };
    let cwd = TermTarget::cwd_of(thread.s("worktreePath"), root.as_deref());
    let vars = TermTarget::passed_vars(|k| std::env::var(k).ok());
    Ok(TermTarget { key: key.clone(), env, cwd, label: thread.s("title").unwrap_or("").to_string(), vars })
}

/// The key a command line names: `<env>:<thread>` when the part before the first `:` is a
/// known machine, else a thread id (on `--env`, or the first machine that has it).
fn find_key(api: &t3code_nvim_mcp::T3, envs: &[Env], thread: &str, env: Option<&str>) -> R<ThreadKey> {
    let bad = |e: t3code_nvim_model::ParseKeyError| local(e);
    if let Some(e) = env {
        return ThreadKey::new(e, thread).map_err(bad);
    }
    if let Some((e, _)) = thread.split_once(':') {
        if envs.iter().any(|x| x.id == e) {
            return thread.parse().map_err(bad);
        }
    }
    for e in envs {
        let args = json!({"environmentId": e.id, "threadId": thread, "view": "activity", "afterPosition": 0, "limit": 1, "maxCharsPerItem": 400});
        if api.tool("t3_thread_read", args).is_ok() {
            return ThreadKey::new(&e.id, thread).map_err(bad);
        }
    }
    Err(local(format!("no thread {thread} on any machine")))
}

fn backends(cfg: &DaemonConfig) -> Backends {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_else(|| "/".into());
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into());
    Backends {
        ssh: SshBackend {
            program: "ssh".into(),
            hosts_file: cfg.hosts_file.clone(),
            control_dir: cfg.cache_dir.clone(),
            path: std::env::var_os("PATH"),
        },
        local: LocalBackend { shell, home },
    }
}

/// `t3code-nvim term`: replace this process with the thread's shell. A failure before that is shown,
/// and (in a terminal) waits for Enter, so a pane doesn't vanish with its error.
pub fn cmd_term(a: TermArgs) -> R<()> {
    let print = a.print;
    let r = term(a);
    match r {
        Err(e) if !print => {
            eprintln!("t3code-nvim term: {e}");
            if unsafe { libc::isatty(0) } == 1 {
                eprint!("[press Enter to close]");
                let mut s = String::new();
                let _ = std::io::stdin().read_line(&mut s);
            }
            std::process::exit(1);
        }
        r => r,
    }
}

fn term(a: TermArgs) -> R<()> {
    let cfg = DaemonConfig::from_env(None);
    let key: ThreadKey = a.key.parse().map_err(local)?;
    let target = match a.machine {
        Some(label) => {
            let env = Env { id: key.env().to_string(), label, local: a.local };
            TermTarget { key, env, cwd: a.cwd.filter(|c| !c.is_empty()), label: String::new(), vars: vec![] }
        }
        None => {
            let api = client(&cfg)?;
            let (_, envs) = api.environments()?;
            resolve(&api, &envs, &key)?
        }
    };
    let tc = t3code_nvim_daemon::term::term_config(&cfg);
    let route = tc.routes.route_for(&target.env);
    let (_, open) = pick(&backends(&cfg), &route, &target).map_err(local)?;
    let Open::Exec(cmd) = open else {
        return Err(local("streaming terminal backends are not supported yet"));
    };
    if a.print {
        println!("{}", cmd.shell_line());
        if let Some(d) = &cmd.cwd {
            println!("cwd {}", d.display());
        }
        return Ok(());
    }
    let err = cmd.command().exec();
    Err(local(format!("could not run {}: {err}", cmd.program)))
}

/// `t3code-nvim term-session`.
pub fn cmd_term_session(a: TermSessionArgs) -> R<()> {
    let cfg = DaemonConfig::from_env(None);
    let host = t3code_nvim_daemon::term::host(&cfg);
    if a.prune {
        return prune(&cfg, &host, a.dry_run);
    }
    let api = client(&cfg)?;
    let (_, envs) = api.environments()?;
    let key = find_key(&api, &envs, a.thread.as_deref().unwrap_or(""), a.env.as_deref())?;
    let target = resolve(&api, &envs, &key)?;
    let mode = if a.no_attach {
        OpenMode::Background
    } else if crate::zellij::in_zellij() {
        OpenMode::Switch
    } else {
        OpenMode::Attach
    };
    let opened = host.open_session(&target, mode).map_err(local)?;
    for w in &opened.warnings {
        eprintln!("t3code-nvim: {w}");
    }
    match opened.exec {
        None => {
            println!("{}", opened.session);
            Ok(())
        }
        Some(cmd) => {
            let err = cmd.command().exec();
            Err(local(format!("could not run zellij: {err}")))
        }
    }
}

/// One reading of a thread for prune.
fn read_thread(api: &t3code_nvim_mcp::T3, key: &ThreadKey) -> Seen {
    let args = json!({"environmentId": key.env(), "threadId": key.thread(), "view": "activity", "afterPosition": 0, "limit": 1, "maxCharsPerItem": 400});
    match api.tool("t3_thread_read", args) {
        Ok(d) => Seen::Row(obj(d.get("thread").cloned().unwrap_or_default())),
        Err(e) if e.kind() == t3code_nvim_proto::ErrorKind::NotFound => Seen::NotFound,
        Err(e) => Seen::Unknown(e.to_string()),
    }
}

/// `t3code-nvim term-session --prune`: each `t3@…` session's thread, read once, judged by the
/// lifecycle policy (`[lifecycle]` in t3code-nvim.toml) as the daemon would have.
fn prune<Z: t3code_nvim_term::ZellijCli>(
    cfg: &DaemonConfig,
    host: &t3code_nvim_term::ZellijSessionHost<Z>,
    dry_run: bool,
) -> R<()> {
    let all = host.all_sessions().map_err(local)?;
    // files of sessions that are gone (exited by hand, killed elsewhere)
    for s in host.forget_stale(&all) {
        println!("{:<10} {s}  (session gone: its files removed)", "forget");
    }
    let sessions = host.list_sessions().map_err(local)?;
    if sessions.is_empty() {
        println!("no {}… sessions", host.prefix());
        return Ok(());
    }
    let policy = t3code_nvim_daemon::term::lifecycle_policy(cfg);
    let (_, journal) = t3code_nvim_daemon::store::restore(&cfg.baseline_file(), &cfg.journal_file());
    let api = client(cfg)?;
    let (_, envs) = api.environments()?;
    let mut failed = 0;
    for s in sessions {
        let Some(meta) = host.meta(&s.name) else {
            println!("{:<10} {}  (no t3code-nvim session file: not judged)", "keep", s.name);
            continue;
        };
        let key = meta.key;
        let seen = if envs.iter().any(|e| e.id == key.env()) {
            // "not found" twice, 2 s apart, before it counts as gone (one could be a hiccup)
            let mut seen = read_thread(&api, &key);
            if seen == Seen::NotFound {
                std::thread::sleep(std::time::Duration::from_secs(2));
                seen = match read_thread(&api, &key) {
                    Seen::NotFound => Seen::NotFound,
                    Seen::Row(_) => Seen::Unknown("found on the second reading".into()),
                    u => u,
                };
            }
            seen
        } else {
            Seen::Unknown(format!("machine {} is not linked", key.env()))
        };
        let (ev, verb) = decide(&policy, &key, &seen, &journal);
        let why = match (&ev, &seen) {
            (Some(ev), _) => format!("{ev:?}"),
            (None, Seen::Unknown(m)) => format!("couldn't read the thread: {m}"),
            (None, _) => "active".into(),
        };
        let kill = matches!(verb, t3code_nvim_lifecycle::Verb::Kill | t3code_nvim_lifecycle::Verb::Close);
        let what = match (kill, dry_run) {
            (false, _) => "keep",
            (true, true) => "would kill",
            (true, false) => "kill",
        };
        println!("{what:<10} {}  {key}  ({why})", s.name);
        if kill && !dry_run {
            if let Err(e) = host.kill_session(&s.name) {
                eprintln!("t3code-nvim: {}: {e}", s.name);
                failed += 1;
            }
        }
    }
    if failed > 0 {
        return Err(local(format!("{failed} session(s) could not be killed")));
    }
    Ok(())
}

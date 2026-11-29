//! `t3code-nvim serve` (the daemon) and `t3code-nvim ctl` (a debug client for it).
use crate::api::{T3Error, R};
use serde_json::Value;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use t3code_nvim_daemon::{connect_or_spawn, process, ConnectOpts, DaemonConfig, Sinks};
use t3code_nvim_proto::request::Role;
use t3code_nvim_proto::Frame;

#[derive(clap::Args)]
pub struct ServeArgs {
    /// detach: fork into the background, log to ~/.cache/t3code-nvim/daemon.log
    #[arg(long)]
    detach: bool,
    /// stay in the foreground, logging to stderr (the default)
    #[arg(long, conflicts_with = "detach")]
    foreground: bool,
    /// the socket (default $T3CODE_NVIM_SOCKET, else $XDG_RUNTIME_DIR/t3code-nvim/sock)
    #[arg(long)]
    socket: Option<PathBuf>,
    /// print the version clients must say hello with, and exit
    #[arg(long)]
    print_version: bool,
}

pub fn serve(a: ServeArgs) -> R<()> {
    if a.print_version {
        println!("{}", t3code_nvim_daemon::build_version());
        return Ok(());
    }
    let _ = a.foreground;
    let cfg = DaemonConfig::from_env(a.socket);
    let local = |e: std::io::Error| T3Error::Local(e.to_string());
    if a.detach {
        process::daemonize(&cfg.log_file()).map_err(local)?;
    }
    process::scrub_zellij_env();
    process::ignore_sighup();
    // Another daemon holds the lock: if it answers, it serves and we leave quietly. If it
    // doesn't, it is draining on its way out: wait for its lock (up to 8 s) and take over.
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(b) = t3code_nvim_daemon::bind(cfg.clone()).map_err(local)? {
            b.run(Sinks::configured(&cfg));
            return Ok(());
        }
        if std::os::unix::net::UnixStream::connect(&cfg.socket).is_ok() || Instant::now() >= until {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[derive(clap::Args)]
pub struct CtlArgs {
    /// the method (`status`, `list.sub`, `thread.open`, …)
    method: String,
    /// its params, as JSON
    params: Option<String>,
    /// then print events as JSON lines until the daemon hangs up (or --for runs out)
    #[arg(long)]
    follow: bool,
    /// stop following after this many seconds
    #[arg(long = "for")]
    for_secs: Option<f64>,
    /// the socket (default $T3CODE_NVIM_SOCKET, else $XDG_RUNTIME_DIR/t3code-nvim/sock)
    #[arg(long)]
    socket: Option<PathBuf>,
    /// don't start a daemon when none is running
    #[arg(long)]
    no_spawn: bool,
    /// the role to say hello as
    #[arg(long, default_value = "cli", value_parser = ["cli", "aux", "main", "inbox"])]
    role: String,
    /// seconds to wait for the answer
    #[arg(long, default_value_t = 90.0)]
    timeout: f64,
}

pub fn ctl(a: CtlArgs) -> R<()> {
    let socket = a.socket.unwrap_or_else(t3code_nvim_daemon::config::socket_path);
    let role: Role = serde_json::from_value(Value::from(a.role.clone())).map_err(|e| T3Error::Local(e.to_string()))?;
    let mut opts = ConnectOpts::new(socket, role);
    // run in a pane, it says where (so a `main` ctl can stand in for the T3 tab's Neovim)
    opts.zellij = crate::panes::zellij_here();
    if a.no_spawn {
        opts.spawn = None;
    }
    let params = match &a.params {
        Some(p) => serde_json::from_str::<Value>(p).map_err(|e| T3Error::Local(format!("params: {e}")))?,
        None => Value::Null,
    };
    let fail = |e: t3code_nvim_daemon::ClientError| T3Error::Local(e.to_string());
    let mut conn = connect_or_spawn(&opts).map_err(fail)?;
    let res = conn.call(&a.method, params, Duration::from_secs_f64(a.timeout.max(0.1)));
    match res {
        Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default()),
        Err(e) => {
            if !a.follow {
                return Err(fail(e));
            }
            eprintln!("t3code-nvim: {e}");
        }
    }
    if !a.follow {
        return Ok(());
    }
    let until = a.for_secs.map(|s| Instant::now() + Duration::from_secs_f64(s.max(0.0)));
    use std::io::Write;
    loop {
        let wait = until.map(|u| u.saturating_duration_since(Instant::now())).unwrap_or(Duration::from_secs(3600));
        if wait.is_zero() {
            break;
        }
        match conn.next_event(wait) {
            Some(f @ Frame::Notification { .. }) => {
                let mut o = std::io::stdout().lock();
                if writeln!(o, "{}", f.to_value()).and_then(|_| o.flush()).is_err() {
                    break;
                }
            }
            Some(_) => {}
            None if conn.is_closed() => break,
            None => {}
        }
    }
    Ok(())
}

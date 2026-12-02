//! t3code-nvim: T3 Code threads in Zellij, wired into the Zellij inbox.
//!
//! The T3 server (desktop app or `t3 up` service) stays the source of truth, so the phone / web
//! client keeps working. t3code-nvim is one more client of it: a daemon (`t3code-nvim serve`) talks to the
//! local server's MCP endpoint (/mcp), which also reaches every linked environment; Neovim
//! (`nvim/lua/t3`) draws the thread list and chats; each thread that needs you gets a notifier
//! pane in the session's inbox tab, which Zellij's attention tracker lists.
mod api;
mod daemon_cmd;
mod list;
mod panes;
mod restart;
mod term;
mod up;
mod util;
mod zellij;

use api::*;
use clap::{Parser, Subcommand};
use util::*;

#[derive(Parser)]
#[command(name = "t3code-nvim", about = "T3 Code threads in Zellij, wired into the Zellij inbox", version)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// start or attach the zellij session (default)
    Up(up::UpArgs),
    /// after a rebuild: hand the daemon over to this binary and recreate the session in the
    /// background with the new layout; needs no terminal (for agents and scripts)
    Restart(restart::RestartArgs),
    /// print threads and their state, on every machine
    List {
        #[arg(long)]
        all: bool,
    },
    /// open (or switch to) a thread's terminal session: a Zellij session `t3@<machine>-<tag>`
    /// whose every pane and tab is a shell on the thread's machine, in its worktree
    TermSession(term::TermSessionArgs),
    /// a thread's shell on its machine (what a terminal session's panes run)
    Term(term::TermArgs),
    /// sign t3code-nvim in to T3 (approve it in the browser; pick Full access)
    Login {
        /// just print the URL
        #[arg(long)]
        no_browser: bool,
        /// instead: create t3code-nvim's own session on this machine's T3 for answering
        /// secret requests (`t3 auth session issue`; T3 Settings → Access lists it)
        #[arg(long)]
        secrets: bool,
    },
    /// run the t3code-nvim daemon (started on demand by its clients)
    #[command(hide = true)]
    Serve(daemon_cmd::ServeArgs),
    /// debug client: call one daemon method and print the answer (and, with --follow, events)
    #[command(hide = true)]
    Ctl(daemon_cmd::CtlArgs),
    /// a thread's notifier pane in the inbox tab (started by the daemon)
    #[command(hide = true)]
    NotifyPane(panes::NotifyArgs),
    /// the inbox tab's home pane (started by the layout)
    #[command(hide = true)]
    InboxPane(panes::InboxArgs),
}

fn run(cli: Cli) -> R<()> {
    match cli.cmd {
        None => up::cmd_up(up::UpArgs::default()),
        Some(Cmd::Up(a)) => up::cmd_up(a),
        Some(Cmd::Restart(a)) => restart::cmd_restart(a),
        Some(Cmd::List { all }) => list::cmd_list(all),
        Some(Cmd::TermSession(a)) => term::cmd_term_session(a),
        Some(Cmd::Term(a)) => term::cmd_term(a),
        Some(Cmd::Serve(a)) => daemon_cmd::serve(a),
        Some(Cmd::Ctl(a)) => daemon_cmd::ctl(a),
        Some(Cmd::NotifyPane(a)) => panes::notify_pane(a),
        Some(Cmd::InboxPane(a)) => panes::inbox_pane(a),
        Some(Cmd::Login { secrets: true, .. }) => login_secrets(),
        Some(Cmd::Login { no_browser, .. }) => {
            login(!no_browser)?;
            println!("signed in; token saved to {}", token_file().display());
            Ok(())
        }
    }
}

/// `login --secrets`: the session secret requests are answered with, saved where the daemon
/// reads it.
fn login_secrets() -> R<()> {
    let cfg = t3code_nvim_daemon::DaemonConfig::from_env(None);
    let tok = t3code_nvim_t3rpc::issue_token(&cfg.t3_cli)
        .map_err(|e| T3Error::Local(format!("creating a T3 session: {e}")))?;
    t3code_nvim_daemon::store::write_atomic(&cfg.rpc_token_file, format!("{tok}\n").as_bytes())
        .map_err(|e| T3Error::Local(format!("saving the session to {}: {e}", cfg.rpc_token_file.display())))?;
    println!(
        "created t3code-nvim's T3 session for secret requests (T3 Settings → Access: \"{}\", lasts {}); saved to {}",
        t3code_nvim_t3rpc::LABEL,
        t3code_nvim_t3rpc::TTL,
        cfg.rpc_token_file.display()
    );
    Ok(())
}

fn main() {
    // die quietly on a closed pipe (`t3code-nvim list | head`), like other CLI tools
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    if let Err(e) = run(Cli::parse()) {
        eprintln!("t3code-nvim: {e}");
        std::process::exit(1);
    }
}

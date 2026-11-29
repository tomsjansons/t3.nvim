//! t3z: T3 Code threads as Zellij panes, wired into the Zellij inbox.
//!
//! The T3 server (desktop app or `t3 up` service) stays the source of truth, so the phone / web
//! client keeps working. t3z is one more client of it: it talks to the local server's MCP
//! endpoint (/mcp), which also reaches every linked environment, and emits the terminal signals
//! Zellij's attention tracker understands (OSC 777 notify = Needs You, OSC 133 D;1 = Failed).
mod api;
mod board;
mod daemon_cmd;
mod tui;
mod util;
mod watch;
mod zellij;

use api::*;
use clap::{Parser, Subcommand};
use std::os::unix::process::CommandExt;
use std::process::Command;
use util::*;
use zellij::*;

#[derive(Parser)]
#[command(name = "t3z", about = "T3 Code threads as Zellij panes, wired into the Zellij inbox", version)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(clap::Args, Default)]
struct UpArgs {
    /// open in the Zellij desktop terminal app
    #[arg(long)]
    app: bool,
    /// (re)write ~/.config/zellij/layouts/t3.kdl and exit
    #[arg(long)]
    write_layout: bool,
    /// kill the existing t3 session first (to pick up a new layout)
    #[arg(long)]
    fresh: bool,
    /// board tab + a tab per project, instead of the split
    #[arg(long)]
    tabs: bool,
    /// chat view: Neovim (default when installed) or the plain terminal one
    #[arg(long, value_parser = ["nvim", "plain"])]
    view: Option<String>,
    /// list collapsed chats one per line above the open one (default: one row of titles)
    #[arg(long)]
    stack_list: bool,
    /// board width in the split layout
    #[arg(long, default_value = "30%")]
    board_width: String,
}

#[derive(Subcommand)]
enum Cmd {
    /// start or attach the zellij session (default)
    Up(UpArgs),
    #[command(hide = true)]
    Placeholder,
    /// thread list + automatic pane sync
    Board {
        /// also open panes by themselves for running / waiting / recently finished threads
        #[arg(long)]
        auto: bool,
        /// auto-open finished threads this recent
        #[arg(long, default_value_t = 12.0)]
        recent_hours: f64,
        #[arg(long, default_value = "split", value_parser = ["split", "tabs", "here"])]
        layout: String,
        #[arg(long, value_parser = ["nvim", "plain"])]
        view: Option<String>,
        /// seconds between refreshes of this machine
        #[arg(long, default_value_t = 2.0)]
        local_every: f64,
        /// seconds between refreshes of linked machines
        #[arg(long, default_value_t = 10.0)]
        remote_every: f64,
    },
    /// JSON-lines bridge for the Neovim view (used by lua/t3)
    Bridge {
        thread: String,
        #[arg(long)]
        env: Option<String>,
        #[arg(long, default_value_t = 60)]
        history: i64,
        #[arg(long)]
        keep: bool,
    },
    /// live transcript + reply box for one thread
    Watch {
        thread: String,
        /// environment id (default: this machine)
        #[arg(long)]
        env: Option<String>,
        #[arg(short, long)]
        verbose: bool,
        #[arg(long, default_value_t = 40)]
        history: i64,
        /// don't exit when the thread is settled
        #[arg(long)]
        keep: bool,
    },
    /// print threads and their state, on every machine
    List {
        #[arg(long)]
        all: bool,
    },
    /// sign t3z in to T3 (approve it in the browser; pick Full access)
    Login {
        /// just print the URL
        #[arg(long)]
        no_browser: bool,
    },
    /// run the t3z daemon (started on demand by its clients)
    #[command(hide = true)]
    Serve(daemon_cmd::ServeArgs),
    /// debug client: call one daemon method and print the answer (and, with --follow, events)
    #[command(hide = true)]
    Ctl(daemon_cmd::CtlArgs),
}

fn default_view(v: Option<String>) -> String {
    v.unwrap_or_else(|| if which("nvim").is_some() { "nvim" } else { "plain" }.into())
}

fn kdl(s: &str) -> String {
    serde_json::to_string(s).unwrap() // a KDL string literal (same escapes as JSON for our paths)
}

fn layout_kdl(a: &UpArgs, view: &str) -> String {
    let exe = kdl(&self_exe());
    let head = "layout {\n    default_tab_template {\n        pane size=1 borderless=true { plugin location=\"tab-bar\"; }\n        children\n        pane size=1 borderless=true { plugin location=\"status-bar\"; }\n    }\n    tab name=\"T3\" focus=true {\n";
    let body = if a.tabs {
        format!("        pane name=\"T3 board\" command={exe} {{ args \"board\" \"--layout\" \"tabs\" \"--view\" \"{view}\"; }}\n    }}\n}}\n")
    } else {
        format!(
            "        pane split_direction=\"vertical\" {{\n            pane name=\"T3 board\" size={width} focus=true command={exe} {{ args \"board\" \"--layout\" \"split\" \"--view\" \"{view}\"; }}\n            pane stacked=true stack_orientation=\"{orientation}\" {{\n                pane name=\"{CHATS_PLACEHOLDER}\" command={exe} {{ args \"placeholder\"; }}\n            }}\n        }}\n    }}\n}}\n",
            width = kdl(&a.board_width),
            orientation = if a.stack_list { "vertical" } else { "horizontal" },
        )
    };
    format!("{head}{body}")
}

fn cmd_up(a: UpArgs) -> R<()> {
    let layout = config_home().join("zellij/layouts/t3.kdl");
    let view = default_view(a.view.clone());
    let _ = std::fs::create_dir_all(layout.parent().unwrap());
    std::fs::write(&layout, layout_kdl(&a, &view)).map_err(|e| T3Error::Local(format!("{}: {e}", layout.display())))?;
    if a.write_layout {
        println!("wrote {}", layout.display());
        return Ok(());
    }
    // sign in now, so a token problem shows up here, not in a pane
    match T3::new().and_then(|api| api.tool("t3_environment_links", serde_json::json!({}))) {
        Ok(_) => {}
        Err(T3Error::NeedLogin(m)) => {
            println!("t3z: {}; opening the T3 approval page…", m.split(':').next().unwrap_or(&m));
            login(true)?;
        }
        Err(e) => return Err(e),
    }
    let sess = session();
    let layout = layout.to_string_lossy().into_owned();
    let mut sessions: Vec<String> = zj(&["list-sessions", "--short", "--no-formatting"]).split_whitespace().map(String::from).collect();
    if a.fresh && sessions.contains(&sess) {
        zj(&["kill-session", &sess]);
        zj(&["delete-session", &sess, "--force"]);
        sessions.retain(|s| s != &sess);
    }
    let have = sessions.contains(&sess);
    if in_zellij() {
        if have {
            zj(&["action", "switch-session", &sess]);
        } else {
            zj(&["action", "new-tab", "--layout", &layout, "--name", "T3"]);
        }
        return Ok(());
    }
    let e = if a.app {
        if !have {
            let _ = Command::new("zellij").args(["attach", "--create-background", &sess, "options", "--default-layout", &layout]).status();
        }
        Command::new("zellij").args(["terminal", &sess]).exec()
    } else if have {
        Command::new("zellij").args(["attach", &sess]).exec()
    } else {
        Command::new("zellij").args(["--session", &sess, "--new-session-with-layout", &layout]).exec()
    };
    err(format!("zellij: {e}"))
}

/// The right side while the board's cursor is on a thread without an open chat.
fn cmd_placeholder() -> ! {
    unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
    use std::io::Write;
    print!("\x1b[?25l");
    let mut last: Option<(String, (usize, usize))> = None;
    loop {
        let sel: serde_json::Value = std::fs::read_to_string(board::selection_file())
            .ok()
            .and_then(|s| serde_json::from_str(if s.is_empty() { "{}" } else { &s }).ok())
            .unwrap_or(serde_json::json!({}));
        let key = (sel.to_string(), term_size());
        if last.as_ref() != Some(&key) {
            last = Some(key);
            let mut out = vec!["\x1b[2J\x1b[H".to_string(), String::new()];
            if let Some(title) = sel.s("title") {
                let s = style(sel.s("state").unwrap_or("idle"));
                let ago_s = sel.s("updatedAt").map(|u| format!("{} ago", ago(Some(u))));
                let where_: Vec<String> = [sel.s("env_label").map(String::from), sel.s("project").map(String::from), sel.s("model").map(String::from), ago_s]
                    .into_iter()
                    .flatten()
                    .filter(|x| !x.is_empty())
                    .collect();
                out.push(format!("  {}", c(BOLD, title)));
                out.push(format!("  {}{}", c(s.col, &format!("{} {}", s.glyph, s.label)), c(DIM, &format!("  ·  {}", where_.join(" · ")))));
                out.push(String::new());
                out.push(c(DIM, "  Not open. Press Enter on the board to open this chat here."));
            } else {
                out.push(c(DIM, "  Pick a thread on the left."));
            }
            out.push(String::new());
            out.push(c(
                DIM,
                "  ↑↓ / j k          move; an open chat shows here as you go\n  Enter             open the chat (or jump into it) to type\n  Alt ←  /  Alt h   back to the board (Zellij's move-focus)",
            ));
            let mut o = std::io::stdout().lock();
            if write!(o, "{}", out.join("\n")).and_then(|_| o.flush()).is_err() {
                std::process::exit(0); // the pane is gone
            }
        }
        if unsafe { libc::getppid() } == 1 {
            std::process::exit(0); // orphaned: the session was killed
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}

fn run(cli: Cli) -> R<()> {
    match cli.cmd {
        None => cmd_up(UpArgs { board_width: "30%".into(), ..Default::default() }),
        Some(Cmd::Up(a)) => cmd_up(a),
        Some(Cmd::Placeholder) => cmd_placeholder(),
        Some(Cmd::Board { auto, recent_hours, layout, view, local_every, remote_every }) => board::Board::new(board::BoardArgs {
            auto,
            recent_hours,
            layout,
            view: default_view(view),
            local_every,
            remote_every,
        })?
        .run(),
        Some(Cmd::Bridge { thread, env, history, keep }) => {
            match watch::Watcher::new(&thread, env.as_deref(), false, history, !keep, true) {
                Ok(w) => w.run_bridge(),
                // nvim shows bridge errors from the JSON stream
                Err(e) => println!("{}", serde_json::json!({"t": "error", "msg": e.msg()})),
            }
            Ok(())
        }
        Some(Cmd::Watch { thread, env, verbose, history, keep }) => {
            watch::Watcher::new(&thread, env.as_deref(), verbose, history, !keep, false)?.run_plain()
        }
        Some(Cmd::List { all }) => board::cmd_list(all),
        Some(Cmd::Serve(a)) => daemon_cmd::serve(a),
        Some(Cmd::Ctl(a)) => daemon_cmd::ctl(a),
        Some(Cmd::Login { no_browser }) => {
            login(!no_browser)?;
            println!("signed in; token saved to {}", token_file().display());
            Ok(())
        }
    }
}

fn main() {
    // die quietly on a closed pipe (`t3z list | head`), like other CLI tools
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    if let Err(e) = run(Cli::parse()) {
        eprintln!("t3z: {e}");
        std::process::exit(1);
    }
}

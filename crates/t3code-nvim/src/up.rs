//! `t3code-nvim up`: the `t3` Zellij session (plan §4).
//!
//! The layout has two tabs: "T3", the Neovim app (`require('t3').app({main=true})`, the daemon's
//! `main` client), and "T3 inbox", a stack whose home pane is `t3code-nvim inbox-pane` (the session's
//! keep-alive `inbox` client). Each tracked thread's notifier pane joins that stack.
use crate::api::*;
use crate::util::*;
use crate::zellij::*;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

#[derive(clap::Args, Default)]
pub struct UpArgs {
    /// open in the Zellij desktop terminal app
    #[arg(long)]
    pub app: bool,
    /// (re)write the layout (~/.config/zellij/layouts/t3.kdl, or $T3CODE_NVIM_LAYOUT) and exit
    #[arg(long)]
    pub write_layout: bool,
    /// kill the existing session first (to pick up a new layout)
    #[arg(long)]
    pub fresh: bool,
}

/// A KDL string literal (JSON's escapes are KDL's for these).
fn kdl(s: &str) -> String {
    serde_json::to_string(s).expect("a string serialises")
}

/// A path for Vim's `set rtp^=`: backslashes, spaces and commas escaped.
fn vim_opt_path(s: &str) -> String {
    s.replace('\\', "\\\\").replace(' ', "\\ ").replace(',', "\\,")
}

/// The layout, for this executable and plugin directory.
pub fn layout_kdl(exe: &str, rtp: &str) -> String {
    let nvim_args = [
        "--cmd".to_string(),
        format!("set rtp^={}", vim_opt_path(rtp)),
        "--cmd".into(),
        format!("let $T3CODE_NVIM_BIN='{}'", exe.replace('\'', "''")),
        "-c".into(),
        "lua require('t3').app({main=true})".into(),
    ];
    let args = nvim_args.iter().map(|a| kdl(a)).collect::<Vec<_>>().join(" ");
    format!(
        r#"layout {{
    default_tab_template {{
        pane size=1 borderless=true {{ plugin location="tab-bar"; }}
        children
        pane size=1 borderless=true {{ plugin location="status-bar"; }}
    }}
    tab name="T3" focus=true {{
        pane name="T3" focus=true command="nvim" {{
            args {args}
        }}
    }}
    tab name="T3 inbox" {{
        pane stacked=true {{
            pane name="T3 inbox" command={exe} {{ args "inbox-pane"; }}
        }}
    }}
}}
"#,
        exe = kdl(exe)
    )
}

/// Where the layout goes.
fn layout_path() -> PathBuf {
    std::env::var_os("T3CODE_NVIM_LAYOUT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| config_home().join("zellij/layouts/t3.kdl"))
}

/// Write the layout for this executable; where it went.
pub fn write_layout() -> R<PathBuf> {
    let layout = layout_path();
    if let Some(dir) = layout.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&layout, layout_kdl(&self_exe(), &nvim_rtp()))
        .map_err(|e| T3Error::Local(format!("{}: {e}", layout.display())))?;
    Ok(layout)
}

pub fn check_zellij() -> R<()> {
    let out = Command::new("zellij")
        .arg("--version")
        .output()
        .map_err(|e| T3Error::Local(format!("zellij: {e} (is Zellij installed?)")))?;
    let text = String::from_utf8_lossy(&out.stdout);
    match parse_version(&text) {
        Some(v) if v >= MIN_VERSION => Ok(()),
        Some((a, b, c)) => {
            let (x, y, z) = MIN_VERSION;
            err(format!("t3code-nvim needs Zellij {x}.{y}.{z} or newer for its inbox; this is {a}.{b}.{c}"))
        }
        None => err(format!("couldn't read Zellij's version from {:?}", text.trim())),
    }
}

pub fn cmd_up(a: UpArgs) -> R<()> {
    let layout = write_layout()?;
    if a.write_layout {
        println!("wrote {}", layout.display());
        return Ok(());
    }
    check_zellij()?;
    if which("nvim").is_none() {
        return err("t3code-nvim up needs Neovim (nvim) on PATH");
    }
    // sign in now, so a token problem shows up here, not in a pane
    match T3::new().and_then(|api| api.tool("t3_environment_links", serde_json::json!({}))) {
        Ok(_) => {}
        Err(T3Error::NeedLogin(m)) => {
            println!("t3code-nvim: {}; opening the T3 approval page…", m.split(':').next().unwrap_or(&m));
            login(true)?;
        }
        Err(e) => return Err(e),
    }
    let sess = session();
    let here = std::env::var("ZELLIJ_SESSION_NAME").ok().filter(|_| in_zellij());
    if a.fresh && here.as_deref() == Some(sess.as_str()) {
        return err(format!("`t3code-nvim up --fresh` would kill the session it runs in: run it from outside Zellij (or another session than {sess})"));
    }
    let layout = layout.to_string_lossy().into_owned();
    let mut sessions: Vec<String> =
        zj(&["list-sessions", "--short", "--no-formatting"]).split_whitespace().map(String::from).collect();
    if a.fresh && sessions.contains(&sess) {
        zj(&["kill-session", &sess]);
        zj(&["delete-session", &sess, "--force"]);
        sessions.retain(|s| s != &sess);
    }
    let have = sessions.contains(&sess);
    if in_zellij() {
        let has_t3_tab = || {
            let tabs: serde_json::Value = serde_json::from_str(&zj(&["action", "list-tabs", "-j"])).unwrap_or_default();
            tabs.as_array().is_some_and(|t| t.iter().any(|t| t.get("name").and_then(|n| n.as_str()) == Some("T3")))
        };
        if here.as_deref() == Some(sess.as_str()) || (!have && has_t3_tab()) {
            // already here: go to the T3 tab rather than adding a second pair
            zj(&["action", "go-to-tab-name", "T3"]);
        } else if have {
            zj(&["action", "switch-session", &sess]);
        } else {
            // the T3 tabs join the session we're in (its inbox lives there)
            zj(&["action", "new-tab", "--layout", &layout]);
        }
        return Ok(());
    }
    let e = if a.app {
        if !have {
            let _ = Command::new("zellij")
                .args(["attach", "--create-background", &sess, "options", "--default-layout", &layout])
                .status();
        }
        Command::new("zellij").args(["terminal", &sess]).exec()
    } else if have {
        Command::new("zellij").args(["attach", &sess]).exec()
    } else {
        Command::new("zellij").args(["--session", &sess, "--new-session-with-layout", &layout]).exec()
    };
    err(format!("zellij: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layout_has_the_app_and_the_inbox_stack() {
        let k = layout_kdl("/opt/t3code-nvim/bin/t3code-nvim", "/opt/t3code-nvim/share/t3code-nvim/nvim");
        assert!(k.contains(r#"tab name="T3" focus=true"#), "{k}");
        assert!(k.contains(r#"args "--cmd" "set rtp^=/opt/t3code-nvim/share/t3code-nvim/nvim" "--cmd" "let $T3CODE_NVIM_BIN='/opt/t3code-nvim/bin/t3code-nvim'" "-c" "lua require('t3').app({main=true})""#), "{k}");
        assert!(k.contains(r#"tab name="T3 inbox""#) && k.contains("pane stacked=true"), "{k}");
        assert!(
            k.contains(r#"pane name="T3 inbox" command="/opt/t3code-nvim/bin/t3code-nvim" { args "inbox-pane"; }"#),
            "{k}"
        );
    }

    #[test]
    fn odd_paths_are_quoted() {
        let k = layout_kdl("/o'k/t3code-nvim", "/a b,c/nvim");
        assert!(k.contains(r#""set rtp^=/a\\ b\\,c/nvim""#), "{k}");
        assert!(k.contains(r#""let $T3CODE_NVIM_BIN='/o''k/t3code-nvim'""#), "{k}");
    }
}

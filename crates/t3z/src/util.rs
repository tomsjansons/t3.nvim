//! Small shared pieces: colours, thread states, time, terminal size, paths, JSON access.
use chrono::Utc;
use std::path::PathBuf;

// the pure pieces live in t3z-model; re-exported so the rest of the binary reads as before
pub use t3z_model::json::{obj, Get, Obj};
pub use t3z_model::state::style;
pub use t3z_model::text::{c, clen, squash, take, BOLD, DIM};
pub use t3z_model::time::parse_iso;

/// One line, at most n chars (0 = terminal width - 6).
pub fn one_line(s: &str, n: usize) -> String {
    let n = if n == 0 { width() - 6 } else { n };
    t3z_model::text::one_line(s, n)
}

/// How long ago, from the wall clock.
pub fn ago(s: Option<&str>) -> String {
    t3z_model::time::ago(s, Utc::now())
}

pub fn now_f() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

// ── terminal ───────────────────────────────────────────────────────────────
/// Like Python's shutil.get_terminal_size((100, 30)): $COLUMNS/$LINES, then stdout, then the fallback.
pub fn term_size() -> (usize, usize) {
    let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<usize>().ok()).filter(|v| *v > 0);
    let (mut cols, mut lines) = (env("COLUMNS"), env("LINES"));
    if cols.is_none() || lines.is_none() {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        let ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) } == 0;
        let (c, l) = if ok && ws.ws_col > 0 { (ws.ws_col as usize, ws.ws_row as usize) } else { (100, 30) };
        cols = cols.or(Some(c));
        lines = lines.or(Some(l));
    }
    (cols.unwrap(), lines.unwrap())
}

pub fn width() -> usize {
    term_size().0.max(30)
}

// ── paths / env: see t3z-mcp ─────────────────────────────────────────────
pub use t3z_mcp::login::xdg_open;
pub use t3z_mcp::paths::{cache_dir, home, token_file, xdg};
pub use t3z_ops::proc::random_hex;

pub fn config_home() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config")
}

pub fn session() -> String {
    std::env::var("T3Z_SESSION").unwrap_or_else(|_| "t3".into())
}

pub fn done_mode() -> String {
    std::env::var("T3Z_DONE").unwrap_or_else(|_| "needs-you".into())
}

pub fn which(cmd: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(cmd)).find(|p| {
        use std::os::unix::fs::PermissionsExt;
        p.metadata().map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    })
}

pub fn self_exe() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "t3z".into())
}

/// Where the Neovim plugin lives: $T3Z_NVIM_RTP, `nvim/` next to the binary or its repo, or the
/// source tree it was built from.
pub fn nvim_rtp() -> String {
    if let Ok(p) = std::env::var("T3Z_NVIM_RTP") {
        return p;
    }
    if let Ok(exe) = std::env::current_exe().and_then(|p| p.canonicalize()) {
        for up in exe.ancestors().skip(1).take(4) {
            for cand in [up.join("nvim"), up.join("share/t3z/nvim")] {
                if cand.join("lua/t3/init.lua").is_file() {
                    return cand.to_string_lossy().into_owned();
                }
            }
        }
    }
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../nvim").into()
}


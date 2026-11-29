//! Small shared pieces: colours, thread states, time, paths, JSON access.
use chrono::Utc;
use std::path::PathBuf;

// the pure pieces live in t3code-nvim-model; re-exported so the rest of the binary reads as before
pub use t3code_nvim_model::json::{Get, Obj};
pub use t3code_nvim_model::state::style;
pub use t3code_nvim_model::text::{c, one_line, take, BOLD, DIM};

/// How long ago, from the wall clock.
pub fn ago(s: Option<&str>) -> String {
    t3code_nvim_model::time::ago(s, Utc::now())
}

// ── paths / env: see t3code-nvim-mcp ─────────────────────────────────────────────
pub use t3code_nvim_mcp::paths::{token_file, xdg};

pub fn config_home() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config")
}

pub fn session() -> String {
    std::env::var("T3CODE_NVIM_SESSION").unwrap_or_else(|_| "t3".into())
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
        .unwrap_or_else(|| "t3code-nvim".into())
}

/// Where the Neovim plugin lives: $T3CODE_NVIM_RTP, `nvim/` next to the binary or its repo, or the
/// source tree it was built from.
pub fn nvim_rtp() -> String {
    if let Ok(p) = std::env::var("T3CODE_NVIM_RTP") {
        return p;
    }
    if let Ok(exe) = std::env::current_exe().and_then(|p| p.canonicalize()) {
        for up in exe.ancestors().skip(1).take(4) {
            for cand in [up.join("nvim"), up.join("share/t3code-nvim/nvim")] {
                if cand.join("lua/t3/init.lua").is_file() {
                    return cand.to_string_lossy().into_owned();
                }
            }
        }
    }
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../nvim").into()
}


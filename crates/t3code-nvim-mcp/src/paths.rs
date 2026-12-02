//! Where T3 and t3code-nvim keep their files, and this machine's name.
use crate::error::{T3Error, R};
use std::io::Write;
use std::path::PathBuf;
use t3code_nvim_model::Get;

/// `$HOME`.
pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// An XDG base directory: `$var`, else `~/default`.
pub fn xdg(var: &str, default: &str) -> PathBuf {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(default))
}

/// T3's home: `$T3CODE_HOME`, else `~/.t3`.
pub fn t3_home() -> PathBuf {
    std::env::var_os("T3CODE_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".t3"))
}

/// t3code-nvim's config directory (`~/.config/t3code-nvim`).
pub fn conf_dir() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("t3code-nvim")
}

/// t3code-nvim's cache directory (`~/.cache/t3code-nvim`).
pub fn cache_dir() -> PathBuf {
    xdg("XDG_CACHE_HOME", ".cache").join("t3code-nvim")
}

/// The saved MCP token (`~/.config/t3code-nvim/token`).
pub fn token_file() -> PathBuf {
    conf_dir().join("token")
}

/// t3code-nvim's own T3 session, for T3's WebSocket RPC (secret requests):
/// `~/.config/t3code-nvim/rpc-token`. Apart from [`token_file`]: T3 refuses MCP sessions there.
pub fn rpc_token_file() -> PathBuf {
    conf_dir().join("rpc-token")
}

/// The saved token, or `""`.
pub fn read_token() -> String {
    std::fs::read_to_string(token_file()).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// Save the token, readable by the user only.
pub fn save_token(tok: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    std::fs::create_dir_all(conf_dir())?;
    let path = token_file();
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    f.write_all(format!("{tok}\n").as_bytes())
}

/// The local T3 server's origin, from its `userdata/server-runtime.json`.
pub fn server_origin() -> R<String> {
    let missing = || {
        T3Error::Transport(
            "T3 server is not running here (start the T3 app, or `t3 up` for the background service)".into(),
        )
    };
    let raw = std::fs::read_to_string(t3_home().join("userdata/server-runtime.json")).map_err(|_| missing())?;
    let rt: serde_json::Value = serde_json::from_str(&raw).map_err(|_| missing())?;
    origin_of(&rt).ok_or_else(missing)
}

/// The origin in a `server-runtime.json`: its `origin`, else `http://127.0.0.1:<port>`.
pub fn origin_of(rt: &serde_json::Value) -> Option<String> {
    if let Some(o) = rt.s("origin") {
        return Some(o.to_string());
    }
    match rt.get("port") {
        Some(p) if !p.is_null() => Some(format!("http://127.0.0.1:{p}")),
        _ => None,
    }
}

/// This machine's host name.
pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    if unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0 {
        let n = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        return String::from_utf8_lossy(&buf[..n]).into_owned();
    }
    "localhost".into()
}

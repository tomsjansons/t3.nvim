//! Small shared pieces: colours, thread states, time, terminal size, paths, JSON access.
use chrono::Utc;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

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

pub fn sha1_hex(s: &str) -> String {
    sha1_smol::Sha1::from(s).digest().to_string()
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

// ── paths / env ────────────────────────────────────────────────────────────
pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

fn xdg(var: &str, default: &str) -> PathBuf {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(default))
}

pub fn t3_home() -> PathBuf {
    std::env::var_os("T3CODE_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".t3"))
}

pub fn conf_dir() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("t3z")
}

pub fn config_home() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config")
}

pub fn cache_dir() -> PathBuf {
    xdg("XDG_CACHE_HOME", ".cache").join("t3z")
}

pub fn token_file() -> PathBuf {
    conf_dir().join("token")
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

pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    if unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0 {
        let n = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        return String::from_utf8_lossy(&buf[..n]).into_owned();
    }
    "localhost".into()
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

pub fn suffix_lower(p: &str) -> String {
    Path::new(p).extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default()
}

pub fn random_urlsafe(nbytes: usize) -> String {
    use base64::Engine;
    use std::io::Read;
    let mut buf = vec![0u8; nbytes];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut buf);
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}

pub fn xdg_open(url: &str) {
    let _ = Command::new("xdg-open").arg(url).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

/// Run a child to completion, killing it after `timeout`. None if it couldn't start or timed out.
pub fn wait_with_timeout(mut child: Child, timeout: Duration) -> Option<Output> {
    use std::io::Read;
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let to = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_end(&mut b);
        }
        b
    });
    let te = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(e) = err.as_mut() {
            let _ = e.read_to_end(&mut b);
        }
        b
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    Some(Output { status, stdout: to.join().unwrap_or_default(), stderr: te.join().unwrap_or_default() })
}

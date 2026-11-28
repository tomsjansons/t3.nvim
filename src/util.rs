//! Small shared pieces: colours, thread states, time, terminal size, paths, JSON access.
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

pub type Obj = Map<String, Value>;

// ── colours ────────────────────────────────────────────────────────────────
pub const DIM: &str = "2";
pub const BOLD: &str = "1";

pub fn c(code: &str, s: &str) -> String {
    format!("\x1b[{code}m{s}\x1b[0m")
}

/// state -> (glyph, ansi colour, label); same label = same board group. Order = board order.
pub const STATE_STYLE: &[(&str, &str, &str, &str)] = &[
    ("needs_you", "◆", "38;5;208", "needs you"),
    ("limited", "!", "38;5;214", "limited"),
    ("failed", "✗", "38;5;160", "failed"),
    ("done", "✓", "38;5;35", "done"),
    ("running", "●", "38;5;33", "working"),
    ("waiting", "◌", "38;5;33", "working"), // turn ended, but it waits on background tasks / threads
    ("idle", "○", "38;5;245", "idle"),
    ("settled", "·", "38;5;240", "settled"),
];

pub struct Style {
    pub glyph: &'static str,
    pub col: &'static str,
    pub label: &'static str,
}

pub fn style(state: &str) -> Style {
    let s = STATE_STYLE
        .iter()
        .find(|s| s.0 == state)
        .unwrap_or(&STATE_STYLE[6]);
    Style { glyph: s.1, col: s.2, label: s.3 }
}

pub fn state_order(state: &str) -> usize {
    STATE_STYLE.iter().position(|s| s.0 == state).unwrap_or(6)
}

// ── JSON access ────────────────────────────────────────────────────────────
pub trait Get {
    fn s(&self, k: &str) -> Option<&str>;
    fn st(&self, k: &str) -> &str {
        self.s(k).unwrap_or("")
    }
    fn i(&self, k: &str) -> i64;
    fn b(&self, k: &str) -> bool;
    fn arr(&self, k: &str) -> Vec<Value>;
}

impl Get for Obj {
    fn s(&self, k: &str) -> Option<&str> {
        self.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
    }
    fn i(&self, k: &str) -> i64 {
        self.get(k).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))).unwrap_or(0)
    }
    fn b(&self, k: &str) -> bool {
        truthy(self.get(k))
    }
    fn arr(&self, k: &str) -> Vec<Value> {
        self.get(k).and_then(|v| v.as_array()).cloned().unwrap_or_default()
    }
}

impl Get for Value {
    fn s(&self, k: &str) -> Option<&str> {
        self.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
    }
    fn i(&self, k: &str) -> i64 {
        self.get(k).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))).unwrap_or(0)
    }
    fn b(&self, k: &str) -> bool {
        truthy(self.get(k))
    }
    fn arr(&self, k: &str) -> Vec<Value> {
        self.get(k).and_then(|v| v.as_array()).cloned().unwrap_or_default()
    }
}

/// Python truthiness of a JSON value.
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

pub fn obj(v: Value) -> Obj {
    match v {
        Value::Object(m) => m,
        _ => Obj::new(),
    }
}

// ── text ───────────────────────────────────────────────────────────────────
pub fn clen(s: &str) -> usize {
    s.chars().count()
}

pub fn take(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

pub fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One line, at most n chars (0 = terminal width - 6).
pub fn one_line(s: &str, n: usize) -> String {
    let s = squash(s);
    let n = if n == 0 { width() - 6 } else { n };
    if clen(&s) <= n {
        s
    } else {
        take(&s, n.saturating_sub(1)) + "…"
    }
}

pub fn short(env: &str, tid: &str) -> String {
    let h = sha1_smol::Sha1::from(format!("{env}/{tid}")).digest().to_string();
    h[..8].to_string()
}

pub fn sha1_hex(s: &str) -> String {
    sha1_smol::Sha1::from(s).digest().to_string()
}

// ── time ───────────────────────────────────────────────────────────────────
pub fn parse_iso(s: Option<&str>) -> Option<DateTime<Utc>> {
    let s = s?;
    DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&Utc))
}

pub fn ago(s: Option<&str>) -> String {
    let Some(d) = parse_iso(s) else { return String::new() };
    let secs = (Utc::now() - d).num_seconds();
    for (unit, n) in [("d", 86400), ("h", 3600), ("m", 60)] {
        if secs >= n {
            return format!("{}{unit}", secs / n);
        }
    }
    format!("{}s", secs.max(0))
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
    concat!(env!("CARGO_MANIFEST_DIR"), "/nvim").into()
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

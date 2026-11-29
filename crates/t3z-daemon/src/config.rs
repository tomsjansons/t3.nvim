//! [`DaemonConfig`]: every path and knob the daemon uses, so tests can point it at temp dirs
//! and a fake server instead of `~/.config`, `~/.cache` and the real T3.
//!
//! [`DaemonConfig::from_env`] builds the real one, honouring these overrides:
//!
//! | variable | default | what |
//! |---|---|---|
//! | `T3Z_SOCKET` | `$XDG_RUNTIME_DIR/t3z/sock` (else `/tmp/t3z-$UID/sock`) | the socket |
//! | `T3Z_SERVER_URL` | from T3's `server-runtime.json` | the T3 server's origin |
//! | `T3Z_TOKEN_FILE` | `~/.config/t3z/token` | the MCP token |
//! | `T3Z_CACHE_DIR` | `~/.cache/t3z` | baseline, journal, image map, remote image cache, log |
//! | `T3Z_T3_SETTINGS` | `~/.t3/userdata/settings.json` | T3's user settings (`snoozePresets`) |
//! | `T3Z_HOSTS_FILE` | `~/.config/t3z/hosts.json` | SSH hosts of linked machines |
//! | `T3Z_SPOOL_DIR` | `/tmp/t3z` | where `data_b64` attachments are written |
//! | `T3Z_DONE` | `needs-you` | `done`: finished turns are reported as done |
//! | `T3Z_IDLE_EXIT_SECS` | 600 | exit this long after the last client left |
//! | `T3Z_PERSIST_SECS` | 5 | save the signal baseline at most this often |
//! | `T3Z_QUEUE_FRAMES` | 4096 | a client's outgoing queue (frames) before it is reset |
//! | `T3Z_SERVE_VERSION` | the build's | the version the daemon claims (tests of the upgrade path) |
use crate::socket;
use std::path::{Path, PathBuf};
use std::time::Duration;
use t3z_hub::QueueLimits;
use t3z_signals::DoneMode;

/// The daemon's configuration.
#[derive(Clone, Debug)]
pub struct DaemonConfig {
    /// The Unix socket to listen on.
    pub socket: PathBuf,
    /// The lock file held for the daemon's life (single instance).
    pub lock: PathBuf,
    /// t3z's cache directory: `signals.json`, `journal.json`, `images.json`, `remote/`.
    pub cache_dir: PathBuf,
    /// The MCP token file.
    pub token_file: PathBuf,
    /// The T3 server's origin; `None` reads it from T3's `server-runtime.json` on every new
    /// client (the port changes when T3 restarts).
    pub server_url: Option<String>,
    /// T3's user settings.
    pub t3_settings: PathBuf,
    /// `hosts.json`.
    pub hosts_file: PathBuf,
    /// Where `data_b64` attachments are spooled (mode 700, files 600).
    pub spool_dir: PathBuf,
    /// The version the daemon speaks (hellos must match it).
    pub version: String,
    /// Workers per environment for list and follower polls.
    pub poll_workers: usize,
    /// Workers per environment for users' requests (they never queue behind polls).
    pub interactive_workers: usize,
    /// How often the image map and T3's settings are checked for changes.
    pub watch_every: Duration,
    /// How often the environment list is read again.
    pub envs_every: Duration,
    /// How long a graceful shutdown waits for in-flight sends.
    pub drain: Duration,
    /// Exit this long after the last client left.
    pub idle_exit: Duration,
    /// Save the baseline at most this often.
    pub persist_every: Duration,
    /// Per-client outgoing queue limits.
    pub queue: QueueLimits,
    /// How finished turns are reported.
    pub done_mode: DoneMode,
    /// Handle SIGTERM / SIGINT (block them in every thread, `sigwait` in one). Off for
    /// in-process tests.
    pub signals: bool,
    /// Shrink each client socket's send buffer to this (tests of slow clients).
    pub sndbuf: Option<usize>,
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn env_secs(var: &str) -> Option<Duration> {
    std::env::var(var).ok()?.trim().parse::<f64>().ok().filter(|s| *s >= 0.0).map(Duration::from_secs_f64)
}

/// The version this build speaks: the package version plus the executable's mtime, so a
/// rebuilt client replaces a daemon still running the old binary.
pub fn build_version() -> String {
    let mtime = std::env::current_exe()
        .and_then(std::fs::metadata)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{}+{mtime}", env!("CARGO_PKG_VERSION"))
}

/// The socket path clients and the daemon agree on: `$T3Z_SOCKET`, else the default.
pub fn socket_path() -> PathBuf {
    env_path("T3Z_SOCKET").unwrap_or_else(socket::default_socket)
}

/// The lock file for a socket: `lock` next to the default `sock`, else `<socket>.lock`.
pub fn lock_for(sock: &Path) -> PathBuf {
    if sock.file_name().is_some_and(|n| n == "sock") {
        sock.with_file_name("lock")
    } else {
        let mut s = sock.as_os_str().to_owned();
        s.push(".lock");
        PathBuf::from(s)
    }
}

impl DaemonConfig {
    /// Everything under `cache_dir` and `socket`, with defaults for the rest; no environment
    /// variables read (tests).
    pub fn with_paths(socket: impl Into<PathBuf>, cache_dir: impl Into<PathBuf>) -> DaemonConfig {
        let socket = socket.into();
        let cache_dir = cache_dir.into();
        DaemonConfig {
            lock: lock_for(&socket),
            socket,
            token_file: cache_dir.join("token"),
            server_url: None,
            t3_settings: cache_dir.join("t3-settings.json"),
            hosts_file: cache_dir.join("hosts.json"),
            spool_dir: cache_dir.join("spool"),
            cache_dir,
            version: build_version(),
            poll_workers: 2,
            interactive_workers: 2,
            watch_every: Duration::from_secs(2),
            envs_every: Duration::from_secs(300),
            drain: Duration::from_secs(5),
            idle_exit: Duration::from_secs(600),
            persist_every: Duration::from_secs(5),
            queue: QueueLimits::default(),
            done_mode: DoneMode::NeedsYou,
            signals: false,
            sndbuf: None,
        }
    }

    /// The real configuration: defaults, then the `T3Z_*` overrides (see the module docs),
    /// then `socket` if given (`t3z serve --socket`).
    pub fn from_env(socket: Option<PathBuf>) -> DaemonConfig {
        let socket = socket.unwrap_or_else(socket_path);
        let cache = env_path("T3Z_CACHE_DIR").unwrap_or_else(t3z_mcp::paths::cache_dir);
        let mut c = DaemonConfig::with_paths(socket, cache);
        c.token_file = env_path("T3Z_TOKEN_FILE").unwrap_or_else(t3z_mcp::paths::token_file);
        c.server_url = std::env::var("T3Z_SERVER_URL").ok().filter(|s| !s.is_empty());
        c.t3_settings = env_path("T3Z_T3_SETTINGS").unwrap_or_else(|| t3z_mcp::paths::t3_home().join("userdata/settings.json"));
        c.hosts_file = env_path("T3Z_HOSTS_FILE").unwrap_or_else(t3z_ops::remote::hosts_file);
        c.spool_dir = env_path("T3Z_SPOOL_DIR").unwrap_or_else(|| PathBuf::from("/tmp/t3z"));
        if let Ok(v) = std::env::var("T3Z_SERVE_VERSION") {
            c.version = v;
        }
        c.done_mode = DoneMode::parse(&std::env::var("T3Z_DONE").unwrap_or_default());
        if let Some(d) = env_secs("T3Z_IDLE_EXIT_SECS") {
            c.idle_exit = d;
        }
        if let Some(d) = env_secs("T3Z_PERSIST_SECS") {
            c.persist_every = d;
        }
        if let Some(n) = std::env::var("T3Z_QUEUE_FRAMES").ok().and_then(|s| s.parse::<u64>().ok()) {
            c.queue.frames = n.max(1);
        }
        c.signals = true;
        c
    }

    /// `signals.json`.
    pub fn baseline_file(&self) -> PathBuf {
        self.cache_dir.join("signals.json")
    }

    /// `journal.json`.
    pub fn journal_file(&self) -> PathBuf {
        self.cache_dir.join("journal.json")
    }

    /// `images.json`.
    pub fn images_file(&self) -> PathBuf {
        self.cache_dir.join("images.json")
    }

    /// The remote image cache.
    pub fn remote_cache(&self) -> PathBuf {
        self.cache_dir.join("remote")
    }

    /// `daemon.log` (where a detached daemon's stderr goes).
    pub fn log_file(&self) -> PathBuf {
        self.cache_dir.join("daemon.log")
    }
}

//! The client side: connect to the daemon (starting it when it isn't running), say hello,
//! and make blocking calls while notifications queue up. Used by `t3code-nvim ctl` and the tests, and
//! the template for the Neovim client.
//!
//! [`connect_or_spawn`] follows rev 3 I5:
//! 1. connect; on `ENOENT` / `ECONNREFUSED` (no daemon, or one still starting) spawn
//!    `t3code-nvim serve --detach` and retry with backoff for up to 3 s (spawning again now and then,
//!    in case the first one lost the lock to a daemon that was just exiting);
//! 2. `hello`; on a `version` error send `shutdown{graceful}`, wait for the old daemon to
//!    hang up, and start over once (a fresh daemon of this build comes up).
use serde_json::Value;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use t3code_nvim_model::ThreadKey;
use t3code_nvim_proto::request::{Role, Shutdown, Zellij};
use t3code_nvim_proto::response::Welcome;
use t3code_nvim_proto::{codec, Decoder, ErrorKind, Frame, Hello, Pending, ProtoError, Request, PROTOCOL_VERSION};

/// The default time to wait for a reply.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(90);

/// How to start a daemon.
#[derive(Clone, Debug)]
pub struct SpawnCmd {
    /// The program (`t3code-nvim`).
    pub program: PathBuf,
    /// Its arguments (`serve --detach [--socket …]`).
    pub args: Vec<OsString>,
    /// Extra environment for it (on top of ours).
    pub env: Vec<(OsString, OsString)>,
}

impl SpawnCmd {
    /// This executable's `serve --detach --socket <socket>`.
    pub fn current_exe(socket: &std::path::Path) -> io::Result<SpawnCmd> {
        Ok(SpawnCmd {
            program: daemon_program()?,
            args: vec!["serve".into(), "--detach".into(), "--socket".into(), socket.as_os_str().to_owned()],
            env: vec![],
        })
    }
}

/// The `t3code-nvim` to start a daemon with: this executable, unless it was replaced on disk (Linux
/// then names it `… (deleted)`); then the path we were started as, else `t3code-nvim` on `PATH`. The
/// replacement is a newer build, which is what a new daemon should run.
pub fn daemon_program() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    if !exe.to_string_lossy().ends_with(" (deleted)") && exe.is_file() {
        return Ok(exe);
    }
    let argv0 = std::env::args_os().next().map(PathBuf::from);
    if let Some(p) = argv0.as_ref().filter(|p| p.components().count() > 1 && p.is_file()) {
        return Ok(p.clone());
    }
    let name = argv0.as_ref().and_then(|p| p.file_name()).map(|n| n.to_owned()).unwrap_or_else(|| "t3code-nvim".into());
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let p = dir.join(&name);
        if p.is_file() {
            return Ok(p);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("{} was replaced and no t3code-nvim is on PATH", exe.display()),
    ))
}

/// What to connect to and how to introduce ourselves.
#[derive(Clone, Debug)]
pub struct ConnectOpts {
    /// The socket.
    pub socket: PathBuf,
    /// Our role.
    pub role: Role,
    /// Our version (must equal the daemon's).
    pub version: String,
    /// How to start a daemon when none answers; `None` never spawns.
    pub spawn: Option<SpawnCmd>,
    /// How long to keep trying to reach a daemon: 8 s, longer than a predecessor's graceful
    /// drain (5 s) plus its flush (1 s), so a client arriving mid-shutdown reaches the successor.
    pub wait: Duration,
    /// Our Zellij pane, if any.
    pub zellij: Option<Zellij>,
    /// For `pane` clients: the thread.
    pub key: Option<ThreadKey>,
}

impl ConnectOpts {
    /// Defaults for `role` on `socket`: this build's version, spawning this executable.
    pub fn new(socket: impl Into<PathBuf>, role: Role) -> ConnectOpts {
        let socket = socket.into();
        ConnectOpts {
            spawn: SpawnCmd::current_exe(&socket).ok(),
            socket,
            role,
            version: crate::config::build_version(),
            wait: Duration::from_secs(8),
            zellij: None,
            key: None,
        }
    }

    fn hello(&self) -> Hello {
        Hello {
            role: self.role,
            version: self.version.clone(),
            protocol: PROTOCOL_VERSION,
            pid: std::process::id(),
            zellij: self.zellij.clone(),
            key: self.key.clone(),
        }
    }
}

/// Why a client call failed.
#[derive(Debug)]
pub enum ClientError {
    /// The socket.
    Io(io::Error),
    /// The daemon answered with an error.
    Proto(ProtoError),
    /// No answer in time.
    Timeout,
    /// The daemon hung up.
    Closed,
    /// The daemon runs a newer t3code-nvim than this client: the client should restart.
    Outdated {
        /// The daemon's version.
        daemon: String,
        /// The executable the daemon runs, if it says.
        exe: Option<String>,
    },
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            ClientError::Io(e) => write!(f, "{e}"),
            ClientError::Proto(e) => write!(f, "{} ({})", e.message, e.kind.as_str()),
            ClientError::Timeout => f.write_str("no answer from the daemon"),
            ClientError::Closed => f.write_str("the daemon hung up"),
            ClientError::Outdated { daemon, .. } => {
                write!(f, "t3code-nvim was updated (the daemon runs {daemon}); restart this client")
            }
        }
    }
}

impl std::error::Error for ClientError {}

impl From<io::Error> for ClientError {
    fn from(e: io::Error) -> Self {
        ClientError::Io(e)
    }
}

impl From<ProtoError> for ClientError {
    fn from(e: ProtoError) -> Self {
        ClientError::Proto(e)
    }
}

/// One connection to the daemon.
pub struct Conn {
    stream: UnixStream,
    rx: Receiver<Frame>,
    pending: Pending<()>,
    events: VecDeque<Frame>,
    closed: bool,
    /// The daemon's answer to our hello.
    pub welcome: Option<Welcome>,
}

impl Conn {
    /// Connect without saying hello.
    pub fn connect(socket: &std::path::Path) -> io::Result<Conn> {
        let stream = UnixStream::connect(socket)?;
        let mut r = stream.try_clone()?;
        // bounded: a client that stops taking events stalls its reader, and the daemon resets it
        let (tx, rx) = sync_channel(1024);
        std::thread::Builder::new().name("t3code-nvim-client-read".into()).spawn(move || {
            let mut dec = Decoder::new();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = match r.read(&mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                };
                for f in dec.feed(&buf[..n]).into_iter().flatten() {
                    if tx.send(f).is_err() {
                        return;
                    }
                }
            }
        })?;
        Ok(Conn { stream, rx, pending: Pending::new(), events: VecDeque::new(), closed: false, welcome: None })
    }

    /// Send a frame as is.
    pub fn send_frame(&mut self, f: &Frame) -> Result<(), ClientError> {
        let line = codec::encode(f).map_err(|e| ClientError::Io(io::Error::other(e.to_string())))?;
        self.stream.write_all(&line)?;
        Ok(())
    }

    /// Send raw bytes (tests of bad frames).
    pub fn send_bytes(&mut self, b: &[u8]) -> Result<(), ClientError> {
        self.stream.write_all(b)?;
        Ok(())
    }

    /// Call a method and wait for its answer; notifications that arrive meanwhile are kept
    /// for [`Conn::next_event`].
    pub fn call(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, ClientError> {
        let id = self.pending.start(());
        let params = if params.is_null() { None } else { Some(params) };
        self.send_frame(&Frame::Request { id, method: method.to_string(), params })?;
        self.wait_reply(timeout)
    }

    /// Make a typed request and wait for its answer.
    pub fn request(&mut self, req: &Request, timeout: Duration) -> Result<Value, ClientError> {
        let f = self.pending.call(req, ());
        self.send_frame(&f)?;
        self.wait_reply(timeout)
    }

    fn wait_reply(&mut self, timeout: Duration) -> Result<Value, ClientError> {
        let until = Instant::now() + timeout;
        loop {
            let f = self.recv_until(until)?;
            if let Some(((), outcome)) = self.pending.resolve(&f) {
                return outcome.map_err(ClientError::Proto);
            }
            match &f {
                Frame::Notification { .. } => self.events.push_back(f),
                _ => {
                    if let Some(e) = Pending::<()>::unaddressed(&f) {
                        return Err(ClientError::Proto(e));
                    }
                }
            }
        }
    }

    fn recv_until(&mut self, until: Instant) -> Result<Frame, ClientError> {
        if self.closed {
            return Err(ClientError::Closed);
        }
        match self.rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(f) => Ok(f),
            Err(RecvTimeoutError::Timeout) => Err(ClientError::Timeout),
            Err(RecvTimeoutError::Disconnected) => {
                self.closed = true;
                Err(ClientError::Closed)
            }
        }
    }

    /// The next notification, waiting up to `timeout`: `None` on timeout or when the daemon
    /// hung up ([`Conn::is_closed`] tells which). Stray responses are skipped.
    pub fn next_event(&mut self, timeout: Duration) -> Option<Frame> {
        if let Some(f) = self.events.pop_front() {
            return Some(f);
        }
        let until = Instant::now() + timeout;
        loop {
            match self.recv_until(until) {
                Ok(f @ Frame::Notification { .. }) => return Some(f),
                Ok(_) => continue,
                Err(_) => return None,
            }
        }
    }

    /// Wait for the first notification `pred` accepts, keeping the others queued in order.
    pub fn wait_event(&mut self, timeout: Duration, mut pred: impl FnMut(&str, &Value) -> bool) -> Option<Frame> {
        let until = Instant::now() + timeout;
        let mut skipped = VecDeque::new();
        let found = loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.next_event(left) {
                Some(f) => {
                    let hit = match &f {
                        Frame::Notification { method, params } => pred(method, params.as_ref().unwrap_or(&Value::Null)),
                        _ => false,
                    };
                    if hit {
                        break Some(f);
                    }
                    skipped.push_back(f);
                }
                None => break None,
            }
        };
        skipped.extend(self.events.drain(..));
        self.events = skipped;
        found
    }

    /// The next frame of any kind (queued notifications first), bypassing request matching.
    pub fn next_frame(&mut self, timeout: Duration) -> Result<Frame, ClientError> {
        if let Some(f) = self.events.pop_front() {
            return Ok(f);
        }
        self.recv_until(Instant::now() + timeout)
    }

    /// The daemon hung up.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Wait up to `timeout` for the daemon to hang up (frames meanwhile are dropped).
    pub fn wait_closed(&mut self, timeout: Duration) -> bool {
        let until = Instant::now() + timeout;
        loop {
            match self.recv_until(until) {
                Ok(_) => continue,
                Err(ClientError::Closed) => return true,
                Err(_) => return false,
            }
        }
    }

    /// Say hello.
    pub fn hello(&mut self, h: Hello, timeout: Duration) -> Result<Welcome, ClientError> {
        let v = self.request(&Request::Hello(h), timeout)?;
        let w: Welcome = serde_json::from_value(v).map_err(|e| ClientError::Io(io::Error::other(e.to_string())))?;
        self.welcome = Some(w.clone());
        Ok(w)
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        // ends the reader thread too, and tells the daemon at once
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

/// No daemon there (yet): worth spawning one and retrying.
fn absent(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused)
}

/// Start a daemon, detached from us, without our `ZELLIJ*` variables. `serve --detach` forks
/// and its first process exits at once; reaping it here leaves no zombie.
fn spawn(cmd: &SpawnCmd) -> io::Result<()> {
    let zellij = |k: &OsString| k.to_string_lossy().starts_with("ZELLIJ");
    let mut c = Command::new(&cmd.program);
    // the daemon outlives the pane that started it: it gets no Zellij addressing (rev 3 C4)
    for (k, _) in std::env::vars_os().filter(|(k, _)| zellij(k)) {
        c.env_remove(k);
    }
    c.args(&cmd.args)
        .envs(cmd.env.iter().filter(|(k, _)| !zellij(k)).map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = c.spawn()?;
    std::thread::spawn(move || drop(child.wait()));
    Ok(())
}

/// Connect, starting a daemon if none answers within `opts.wait`.
fn connect_retrying(opts: &ConnectOpts) -> Result<Conn, ClientError> {
    let start = Instant::now();
    let mut last_spawn: Option<Instant> = None;
    let mut pause = Duration::from_millis(20);
    loop {
        match Conn::connect(&opts.socket) {
            Ok(c) => return Ok(c),
            Err(e) if absent(&e) => {
                let Some(cmd) = &opts.spawn else { return Err(e.into()) };
                if start.elapsed() >= opts.wait {
                    return Err(ClientError::Io(io::Error::new(
                        e.kind(),
                        format!("no t3code-nvim daemon on {} after {:?}: {e}", opts.socket.display(), opts.wait),
                    )));
                }
                if last_spawn.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                    spawn(cmd)?;
                    last_spawn = Some(Instant::now());
                }
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(250));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Connect to the daemon, starting or replacing it as needed, and say hello.
///
/// A daemon of another version is replaced only by a newer client ([`crate::config::replaces`]);
/// an older client gets [`ClientError::Outdated`] and should restart.
pub fn connect_or_spawn(opts: &ConnectOpts) -> Result<Conn, ClientError> {
    for attempt in 0..2 {
        let mut c = connect_retrying(opts)?;
        match c.hello(opts.hello(), Duration::from_secs(10)) {
            Ok(_) => return Ok(c),
            Err(ClientError::Proto(e)) if e.kind == ErrorKind::Version => {
                let status = c.call("status", Value::Null, Duration::from_secs(5)).ok();
                let field = |k: &str| status.as_ref().and_then(|s| s.get(k)).and_then(|v| v.as_str()).map(String::from);
                let daemon = field("version").unwrap_or_default();
                if !crate::config::replaces(&opts.version, &daemon) {
                    return Err(ClientError::Outdated { daemon, exe: field("exe") });
                }
                if attempt == 1 || opts.spawn.is_none() {
                    return Err(ClientError::Proto(e));
                }
                // an older daemon: ask it to go, then start ours
                let _ = c.request(&Request::Shutdown(Shutdown { graceful: true }), Duration::from_secs(5));
                c.wait_closed(Duration::from_secs(10));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!("the second attempt returns")
}

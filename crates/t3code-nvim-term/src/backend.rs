//! [`TerminalBackend`]: where a thread's shell runs.
//!
//! v1 backends return [`Open::Exec`]: a command the pane `exec`s, so the backend's own program
//! (ssh, your shell) owns the terminal, with its colours, resize and OSC sequences passing
//! straight through to Zellij. [`Open::Stream`] is for a backend that relays the bytes itself
//! (T3's `terminal.*` WebSocket RPC); the pty bridge it needs is not written yet.
use crate::route::{LOCAL, SSH, T3RPC};
use crate::target::TermTarget;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use t3code_nvim_ops::shell_quote;

/// Why a terminal couldn't be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermError(pub String);

impl std::fmt::Display for TermError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TermError {}

/// A program to run: argv, cwd, extra environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    /// The program (looked up on `PATH` when it has no `/`).
    pub program: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Where it starts (`None`: the caller's cwd).
    pub cwd: Option<PathBuf>,
    /// Variables to set.
    pub env: Vec<(String, String)>,
}

impl CommandSpec {
    /// `program args…` with no cwd or environment of its own.
    pub fn new(program: impl Into<String>, args: impl IntoIterator<Item = impl Into<String>>) -> CommandSpec {
        CommandSpec {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            cwd: None,
            env: vec![],
        }
    }

    /// As a [`std::process::Command`].
    pub fn command(&self) -> std::process::Command {
        let mut c = std::process::Command::new(&self.program);
        c.args(&self.args);
        if let Some(d) = &self.cwd {
            c.current_dir(d);
        }
        for (k, v) in &self.env {
            c.env(k, v);
        }
        c
    }

    /// The argv as one shell-quoted line (for messages: "run: …").
    pub fn shell_line(&self) -> String {
        std::iter::once(&self.program).chain(&self.args).map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ")
    }
}

/// A terminal whose bytes t3code-nvim relays itself (a future T3 RPC backend; TODO(09: the t3rpc spike decides)).
pub trait TermSession: Send {
    /// The next output.
    fn read(&mut self) -> Result<Vec<u8>, TermError>;
    /// Send input.
    fn write(&mut self, b: &[u8]) -> Result<(), TermError>;
    /// The window size changed.
    fn resize(&mut self, cols: u16, rows: u16) -> Result<(), TermError>;
}

/// What opening a terminal gives.
pub enum Open {
    /// `exec` this in the pane.
    Exec(CommandSpec),
    /// Relay this session's bytes (not produced by any v1 backend).
    Stream(Box<dyn TermSession>),
}

impl std::fmt::Debug for Open {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Open::Exec(c) => f.debug_tuple("Exec").field(c).finish(),
            Open::Stream(_) => f.write_str("Stream(..)"),
        }
    }
}

/// Where a thread's shell runs.
pub trait TerminalBackend {
    /// Its name in routes (`ssh`, `local`).
    fn name(&self) -> &'static str;
    /// Whether it can open `target` here; `Err` says why not.
    fn available(&self, target: &TermTarget) -> Result<(), String>;
    /// Open it.
    fn open(&self, target: &TermTarget) -> Result<Open, TermError>;
}

/// The remote command: go to the thread's directory (or home, when it isn't there), then
/// replace the remote side with the user's login shell. `$SHELL` is quoted for the remote
/// shell, so it expands there, not here.
pub fn remote_shell_cmd(cwd: Option<&str>) -> String {
    match cwd {
        Some(d) => format!("cd {} 2>/dev/null || cd; exec \"$SHELL\" -l", shell_quote(d)),
        None => "exec \"$SHELL\" -l".into(),
    }
}

/// `ssh -tt <host> '<cd…; exec "$SHELL" -l>'`, sharing a connection with t3code-nvim's other SSH use
/// (the same ControlMaster socket as attachments and image fetches).
#[derive(Clone, Debug)]
pub struct SshBackend {
    /// The ssh binary.
    pub program: String,
    /// `hosts.json` (machine → SSH host).
    pub hosts_file: PathBuf,
    /// Where the control sockets live (`ssh-%C`): t3code-nvim's cache dir, as for `SshRemoteFiles`.
    pub control_dir: PathBuf,
    /// `PATH`, to check that `program` exists (`None`: don't check).
    pub path: Option<OsString>,
}

impl SshBackend {
    /// The argv for `host` and `cwd` (pure; [`TerminalBackend::open`] looks the host up).
    pub fn argv(&self, host: &str, cwd: Option<&str>) -> CommandSpec {
        let ctl = self.control_dir.join("ssh-%C");
        CommandSpec::new(
            self.program.clone(),
            [
                "-tt".to_string(),
                "-o".into(),
                "ConnectTimeout=8".into(),
                "-o".into(),
                "ControlMaster=auto".into(),
                "-o".into(),
                format!("ControlPath={}", ctl.display()),
                "-o".into(),
                "ControlPersist=120".into(),
                "--".into(),
                host.to_string(),
                remote_shell_cmd(cwd),
            ],
        )
    }
}

impl TerminalBackend for SshBackend {
    fn name(&self) -> &'static str {
        SSH
    }

    fn available(&self, _target: &TermTarget) -> Result<(), String> {
        match &self.path {
            Some(p) if find_program(&self.program, p).is_none() => Err(format!("{} is not on PATH", self.program)),
            _ => Ok(()),
        }
    }

    fn open(&self, target: &TermTarget) -> Result<Open, TermError> {
        let host = t3code_nvim_ops::ssh_host(&target.env, &self.hosts_file);
        t3code_nvim_ops::check_host(&host).map_err(|e| TermError(e.to_string()))?;
        let _ = std::fs::create_dir_all(&self.control_dir);
        Ok(Open::Exec(self.argv(&host, target.cwd.as_deref())))
    }
}

/// Your login shell on this machine, in the thread's directory (home when it doesn't exist).
#[derive(Clone, Debug)]
pub struct LocalBackend {
    /// The shell (`$SHELL`, else `/bin/sh`).
    pub shell: String,
    /// The home directory, where the shell starts when the thread's directory is missing.
    pub home: PathBuf,
}

impl LocalBackend {
    /// The argv for `cwd`, given whether it exists (pure).
    pub fn argv(&self, cwd: Option<&str>, exists: bool) -> CommandSpec {
        let mut c = CommandSpec::new(self.shell.clone(), ["-l"]);
        c.cwd = Some(match cwd {
            Some(d) if exists => PathBuf::from(d),
            _ => self.home.clone(),
        });
        c
    }
}

impl TerminalBackend for LocalBackend {
    fn name(&self) -> &'static str {
        LOCAL
    }

    fn available(&self, _target: &TermTarget) -> Result<(), String> {
        Ok(())
    }

    fn open(&self, target: &TermTarget) -> Result<Open, TermError> {
        let exists = target.cwd.as_deref().is_some_and(|d| Path::new(d).is_dir());
        Ok(Open::Exec(self.argv(target.cwd.as_deref(), exists)))
    }
}

/// The backends known by name.
pub struct Backends {
    /// `ssh`.
    pub ssh: SshBackend,
    /// `local`.
    pub local: LocalBackend,
}

impl Backends {
    /// The backend called `name`; `Err` for `t3rpc` (not written yet) and unknown names.
    pub fn get(&self, name: &str) -> Result<&dyn TerminalBackend, String> {
        match name {
            SSH => Ok(&self.ssh),
            LOCAL => Ok(&self.local),
            T3RPC => Err("t3rpc is not implemented yet".into()),
            other => Err(format!("unknown terminal backend {other:?} (known: ssh, local)")),
        }
    }
}

/// Open `target` with the first backend of `route` that is available. The error lists why
/// each one wasn't.
pub fn pick(backends: &Backends, route: &[String], target: &TermTarget) -> Result<(String, Open), TermError> {
    let mut why = vec![];
    for name in route {
        match backends.get(name).and_then(|b| b.available(target).map(|_| b)) {
            Ok(b) => match b.open(target) {
                Ok(o) => return Ok((name.clone(), o)),
                Err(e) => why.push(format!("{name}: {e}")),
            },
            Err(e) => why.push(format!("{name}: {e}")),
        }
    }
    Err(TermError(format!("no terminal backend for {} ({})", target.env.label, why.join("; "))))
}

/// `program` on `path` (or itself, when it names a path).
pub fn find_program(program: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let exe = |p: &Path| p.metadata().map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false);
    if program.contains('/') {
        return exe(Path::new(program)).then(|| PathBuf::from(program));
    }
    std::env::split_paths(path).map(|d| d.join(program)).find(|p| exe(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use t3code_nvim_model::{Env, ThreadKey};

    fn target(local: bool, cwd: Option<&str>) -> TermTarget {
        TermTarget {
            key: ThreadKey::new("E1", "t1").unwrap(),
            env: Env { id: "E1".into(), label: "devinator".into(), local },
            cwd: cwd.map(String::from),
            label: String::new(),
            vars: vec![],
        }
    }

    fn ssh(hosts: &Path) -> SshBackend {
        SshBackend { program: "ssh".into(), hosts_file: hosts.into(), control_dir: "/c".into(), path: None }
    }

    #[test]
    fn ssh_argv() {
        let dir = tempfile::tempdir().unwrap();
        let hosts = dir.path().join("hosts.json");
        std::fs::write(&hosts, r#"{"devinator": "toms@devinator.ts.net"}"#).unwrap();
        let Open::Exec(c) = ssh(&hosts).open(&target(false, Some("/w/it's"))).unwrap() else { panic!() };
        assert_eq!(c.program, "ssh");
        assert_eq!(
            c.args,
            [
                "-tt",
                "-o",
                "ConnectTimeout=8",
                "-o",
                "ControlMaster=auto",
                "-o",
                "ControlPath=/c/ssh-%C",
                "-o",
                "ControlPersist=120",
                "--",
                "toms@devinator.ts.net",
                "cd '/w/it'\"'\"'s' 2>/dev/null || cd; exec \"$SHELL\" -l",
            ]
        );
        let Open::Exec(c) = ssh(&dir.path().join("none.json")).open(&target(false, None)).unwrap() else { panic!() };
        assert_eq!(c.args[c.args.len() - 3..], ["--", "devinator", "exec \"$SHELL\" -l"], "no hosts.json: the label");
        // a host that would be an ssh option is refused
        std::fs::write(&hosts, r#"{"devinator": "-oProxyCommand=sh -c x"}"#).unwrap();
        let e = ssh(&hosts).open(&target(false, None)).unwrap_err();
        assert!(e.0.contains("not a usable ssh host"), "{e}");
    }

    /// The remote command, run by a local `sh -c` as the remote shell would: it lands in the
    /// directory (quotes, spaces, `$` and all), and `$SHELL` is the remote side's.
    #[test]
    fn remote_cmd_round_trips_through_a_shell() {
        let base = tempfile::tempdir().unwrap();
        for name in ["plain", "with space", "it's", "a\"b", "$HOME", "back\\slash", "semi;colon", "*glob?", "ü-ñ"] {
            let d = base.path().join(name);
            std::fs::create_dir(&d).unwrap();
            let cmd = remote_shell_cmd(Some(d.to_str().unwrap()));
            // "$SHELL" -l on the far side: a fake shell that prints where it started
            let fake = base.path().join("fake-shell");
            std::fs::write(&fake, "#!/bin/sh\npwd\n").unwrap();
            std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
            let out = std::process::Command::new("sh").arg("-c").arg(&cmd).env("SHELL", &fake).output().unwrap();
            assert!(out.status.success(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), d.to_str().unwrap(), "{name}");
        }
        // a missing directory: home instead, quietly
        let fake = base.path().join("fake-shell");
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(remote_shell_cmd(Some("/nonexistent/t3code-nvim")))
            .env("SHELL", &fake)
            .env("HOME", base.path())
            .output()
            .unwrap();
        assert!(out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), base.path().to_str().unwrap());
    }

    #[test]
    fn local_argv() {
        let l = LocalBackend { shell: "/bin/zsh".into(), home: "/home/u".into() };
        let c = l.argv(Some("/w"), true);
        assert_eq!(
            (c.program.as_str(), c.args.clone(), c.cwd.clone()),
            ("/bin/zsh", vec!["-l".to_string()], Some(PathBuf::from("/w")))
        );
        assert_eq!(l.argv(Some("/w"), false).cwd, Some(PathBuf::from("/home/u")));
        assert_eq!(l.argv(None, true).cwd, Some(PathBuf::from("/home/u")));
    }

    #[test]
    fn picks_the_first_available() {
        let b = Backends {
            ssh: SshBackend {
                program: "no-such-ssh-t3code-nvim".into(),
                hosts_file: "/none".into(),
                control_dir: "/c".into(),
                path: Some("/nonexistent".into()),
            },
            local: LocalBackend { shell: "/bin/sh".into(), home: "/".into() },
        };
        let t = target(false, None);
        let (name, _) = pick(&b, &["t3rpc".into(), "ssh".into(), "local".into()], &t).unwrap();
        assert_eq!(name, "local");
        let e = pick(&b, &["t3rpc".into(), "ssh".into(), "bogus".into()], &t).unwrap_err();
        assert!(e.0.contains("t3rpc: t3rpc is not implemented yet"), "{e}");
        assert!(e.0.contains("ssh: no-such-ssh-t3code-nvim is not on PATH"), "{e}");
        assert!(e.0.contains("unknown terminal backend \"bogus\""), "{e}");
    }

    #[test]
    fn shell_lines() {
        assert_eq!(CommandSpec::new("zellij", ["attach", "t3@a b"]).shell_line(), "zellij attach 't3@a b'");
    }
}

//! [`TermHost`]: where a thread's terminals are shown. [`ZellijSessionHost`]: one Zellij
//! session per thread (§9.6).
//!
//! Every open regenerates the session's three files under t3code-nvim's cache dir (rev 3 I2):
//!
//! | file | what |
//! |---|---|
//! | `zellij/<session>.kdl` | your Zellij config with `default_shell` = the wrapper ([`crate::kdl`]) |
//! | `shell/<session>.sh` | the wrapper (mode 700): `t3code-nvim term --key …` ([`crate::script`]) |
//! | `zellij/<session>.json` | [`SessionMeta`]: which thread the session is for (prune, lifecycle) |
//!
//! Then, depending on where it is called from ([`OpenMode`]):
//! - outside Zellij: `zellij -c <kdl> attach --create <session>` (the caller `exec`s it);
//! - inside Zellij: `zellij -c <kdl> attach --create-background <session>`, then
//!   `zellij action switch-session <session>` (the caller `exec`s that);
//! - for the daemon: only the background create; the client switches itself.
//!
//! Verified on Zellij 0.46.1 (throwaway `t3nt-*` sessions): `-c` at creation applies
//! `default_shell` both with a client (`--session`/`attach --create`) and with
//! `--create-background`, for the first pane, `new-pane` and `new-tab` (`new-tab` needs a
//! client attached, as any tab does). `switch-session` from a pane moves that pane's client.
//! A session that exited (resurrectable) is deleted and made afresh: resurrecting would
//! replay its old panes.
use crate::backend::{CommandSpec, TermError};
use crate::target::TermTarget;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use t3code_nvim_model::ThreadKey;

/// One session, as `zellij list-sessions` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    /// Its name.
    pub name: String,
    /// It exited and can only be resurrected.
    pub exited: bool,
}

/// Which thread a session is for (`zellij/<session>.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    /// The session.
    pub session: String,
    /// The thread.
    pub key: ThreadKey,
    /// The machine's label.
    pub machine: String,
    /// The thread's directory, as last opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The thread's title, as last opened.
    #[serde(default)]
    pub label: String,
}

/// Where the open comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenMode {
    /// Create it in the background if needed, and stop there (the daemon).
    Background,
    /// From outside Zellij: give the command that attaches (creating it if needed).
    Attach,
    /// From a Zellij pane: create it in the background if needed, then give the command that
    /// switches this client to it.
    Switch,
}

/// What an open did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
    /// The session.
    pub session: String,
    /// It didn't exist (or had exited) and was created (in [`OpenMode::Attach`]: will be).
    pub created: bool,
    /// What the caller should `exec` now (attach or switch), if anything.
    pub exec: Option<CommandSpec>,
    /// Things to tell the user (a config that couldn't be rewritten cleanly).
    pub warnings: Vec<String>,
}

/// Where a thread's terminals are shown.
pub trait TermHost {
    /// Open (create, attach or switch to) the thread's session.
    fn open_session(&self, target: &TermTarget, mode: OpenMode) -> Result<Opened, TermError>;
    /// Whether the session exists (live or exited).
    fn has_session(&self, name: &str) -> Result<bool, TermError>;
    /// Kill the session, delete it, and forget its files.
    fn kill_session(&self, name: &str) -> Result<(), TermError>;
    /// Every session with t3code-nvim's prefix.
    fn list_sessions(&self) -> Result<Vec<SessionInfo>, TermError>;
}

/// The `zellij` CLI (a fake in tests).
pub trait ZellijCli: Send + Sync {
    /// Run `zellij args…` to completion: (succeeded, stdout, stderr). `scrub`: without the
    /// `ZELLIJ*` variables, so it acts as from outside any session.
    fn run(&self, args: &[String], scrub: bool) -> std::io::Result<(bool, String, String)>;
    /// `zellij args…`, for the caller to exec.
    fn command(&self, args: &[String]) -> CommandSpec {
        CommandSpec::new("zellij", args.to_vec())
    }
}

/// The real `zellij` on `PATH`.
#[derive(Clone, Debug, Default)]
pub struct RealZellij;

impl ZellijCli for RealZellij {
    fn run(&self, args: &[String], scrub: bool) -> std::io::Result<(bool, String, String)> {
        let mut c = std::process::Command::new("zellij");
        c.args(args).stdin(std::process::Stdio::null());
        if scrub {
            for v in ["ZELLIJ", "ZELLIJ_SESSION_NAME", "ZELLIJ_PANE_ID"] {
                c.env_remove(v);
            }
        }
        let out = c.output()?;
        let s = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        Ok((out.status.success(), s(&out.stdout), s(&out.stderr)))
    }
}

/// One Zellij session per thread.
pub struct ZellijSessionHost<Z: ZellijCli = RealZellij> {
    /// The CLI.
    pub zellij: Z,
    /// t3code-nvim's cache dir (`~/.cache/t3code-nvim`): `zellij/` and `shell/` go under it.
    pub cache_dir: PathBuf,
    /// The `t3code-nvim` the wrappers run.
    pub t3code_nvim_exe: String,
    /// Your Zellij config ([`find_user_config`]); `None`: Zellij's defaults.
    pub user_config: Option<PathBuf>,
    /// The session name prefix (`t3@`).
    pub prefix: String,
}

fn io_err(what: &str, p: &Path) -> impl FnOnce(std::io::Error) -> TermError {
    let (what, p) = (what.to_string(), p.display().to_string());
    move |e| TermError(format!("{what} {p}: {e}"))
}

/// Create `dir` (and parents) mode 700, and make an existing one 700 too.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// Write `path` atomically with `mode`: a fresh temp file next to it (a stale one is removed
/// first; never through a symlink), then renamed over it.
fn write_file(path: &Path, text: &str, mode: u32) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("{}.part", path.extension().and_then(|e| e.to_str()).unwrap_or("")));
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .custom_flags(libc_o_nofollow())
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    std::fs::rename(&tmp, path)
}

/// `O_NOFOLLOW` (Linux; 0 elsewhere, where `create_new` still refuses an existing link).
fn libc_o_nofollow() -> i32 {
    if cfg!(target_os = "linux") {
        0o400000
    } else {
        0
    }
}

impl<Z: ZellijCli> ZellijSessionHost<Z> {
    /// The prefix as names and filters use it ([`crate::name::normalize_prefix`] of
    /// [`ZellijSessionHost::prefix`]).
    pub fn prefix(&self) -> String {
        crate::name::normalize_prefix(&self.prefix)
    }

    /// The session for a target.
    pub fn session_for(&self, target: &TermTarget) -> String {
        crate::name::session_name(&self.prefix(), &target.env.label, &target.tag())
    }

    /// `zellij/<session>.kdl`.
    pub fn kdl_path(&self, session: &str) -> PathBuf {
        self.cache_dir.join("zellij").join(format!("{session}.kdl"))
    }

    /// `shell/<session>.sh`.
    pub fn script_path(&self, session: &str) -> PathBuf {
        self.cache_dir.join("shell").join(format!("{session}.sh"))
    }

    /// `zellij/<session>.json`.
    pub fn meta_path(&self, session: &str) -> PathBuf {
        self.cache_dir.join("zellij").join(format!("{session}.json"))
    }

    /// Write the session's config, wrapper and meta for `target`: the session's name, and
    /// warnings to show. A session file of another thread under the same name (a tag
    /// collision) is an error.
    pub fn prepare(&self, target: &TermTarget) -> Result<(String, Vec<String>), TermError> {
        let session = self.session_for(target);
        let (kdl, sh, meta) = (self.kdl_path(&session), self.script_path(&session), self.meta_path(&session));
        if let Some(m) = self.meta(&session) {
            if m.key != target.key {
                return Err(TermError(format!("session {session} already belongs to {} (not {})", m.key, target.key)));
            }
        }
        let mut warnings = vec![];
        for d in [kdl.parent(), sh.parent()].into_iter().flatten() {
            private_dir(d).map_err(io_err("creating", d))?;
        }
        let user = match &self.user_config {
            Some(p) => Some(std::fs::read_to_string(p).map_err(io_err("reading", p))?),
            None => None,
        };
        let script = crate::script::wrapper_script(&self.t3code_nvim_exe, target, &session);
        write_file(&sh, &script, 0o700).map_err(io_err("writing", &sh))?;
        let shell = sh.to_string_lossy();
        let config = crate::kdl::session_config(user.as_deref(), &shell, &session, &target.key.to_string());
        if crate::kdl::count_top_level(&config, "default_shell") != 1 {
            warnings.push(format!(
                "{}: your config's default_shell could not be replaced cleanly; check {}",
                session,
                kdl.display()
            ));
        }
        write_file(&kdl, &config, 0o600).map_err(io_err("writing", &kdl))?;
        let m = SessionMeta {
            session: session.clone(),
            key: target.key.clone(),
            machine: target.env.label.clone(),
            cwd: target.cwd.clone(),
            label: target.label.clone(),
        };
        let text = serde_json::to_string_pretty(&m).unwrap_or_default() + "\n";
        write_file(&meta, &text, 0o600).map_err(io_err("writing", &meta))?;
        Ok((session, warnings))
    }

    /// Every session t3code-nvim has files for.
    pub fn metas(&self) -> Vec<SessionMeta> {
        let Ok(rd) = std::fs::read_dir(self.cache_dir.join("zellij")) else { return vec![] };
        let prefix = self.prefix();
        let mut out: Vec<SessionMeta> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                let stem = p.file_name()?.to_str()?.strip_suffix(".json")?.to_string();
                let m: SessionMeta = serde_json::from_str(&std::fs::read_to_string(&p).ok()?).ok()?;
                // the file is the session's own: its name and its `session` agree
                (m.session == stem).then_some(m)
            })
            .filter(|m| m.session.starts_with(&prefix))
            .collect();
        out.sort_by(|a, b| a.session.cmp(&b.session));
        out
    }

    /// The meta of one session (only when the file says it is that session's).
    pub fn meta(&self, session: &str) -> Option<SessionMeta> {
        let m: SessionMeta = serde_json::from_str(&std::fs::read_to_string(self.meta_path(session)).ok()?).ok()?;
        (m.session == session).then_some(m)
    }

    /// Forget the files of t3code-nvim sessions that no longer exist (`live`: every session there
    /// is); the sessions forgotten.
    pub fn forget_stale(&self, live: &[SessionInfo]) -> Vec<String> {
        let stale: Vec<String> =
            self.metas().into_iter().map(|m| m.session).filter(|s| !live.iter().any(|l| &l.name == s)).collect();
        for s in &stale {
            self.forget(s);
        }
        stale
    }

    /// The sessions t3code-nvim made for `key`.
    pub fn sessions_of(&self, key: &ThreadKey) -> Vec<String> {
        self.metas().into_iter().filter(|m| &m.key == key).map(|m| m.session).collect()
    }

    /// Delete a session's files.
    pub fn forget(&self, session: &str) {
        for p in [self.kdl_path(session), self.script_path(session), self.meta_path(session)] {
            let _ = std::fs::remove_file(p);
        }
    }

    fn z(&self, args: &[&str], scrub: bool) -> Result<(bool, String, String), TermError> {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        self.zellij.run(&args, scrub).map_err(|e| TermError(format!("could not run zellij: {e}")))
    }

    fn session(&self, name: &str) -> Result<Option<SessionInfo>, TermError> {
        Ok(self.all_sessions()?.into_iter().find(|s| s.name == name))
    }

    /// Every session, t3code-nvim's or not.
    pub fn all_sessions(&self) -> Result<Vec<SessionInfo>, TermError> {
        let (ok, out, err) = self.z(&["list-sessions", "--no-formatting"], true)?;
        if !ok {
            // "No active zellij sessions found." is not a failure
            if err.contains("No active")
                || out.contains("No active")
                || (out.trim().is_empty() && !err.contains("rror"))
            {
                return Ok(vec![]);
            }
            return Err(TermError(format!("zellij list-sessions: {}", err.trim())));
        }
        Ok(parse_sessions(&out))
    }

    /// Create the session in the background unless it is live; whether it was created.
    fn ensure_background(&self, session: &str) -> Result<bool, TermError> {
        match self.session(session)? {
            Some(s) if !s.exited => return Ok(false),
            Some(_) => {
                let _ = self.z(&["delete-session", "--force", session], true)?;
            }
            None => {}
        }
        let kdl = self.kdl_path(session);
        let kdl = kdl.to_string_lossy();
        let (ok, _, err) = self.z(&["-c", &kdl, "attach", "--create-background", session], true)?;
        if !ok {
            return Err(TermError(format!("zellij could not create {session}: {}", err.trim())));
        }
        Ok(true)
    }
}

impl<Z: ZellijCli> TermHost for ZellijSessionHost<Z> {
    fn open_session(&self, target: &TermTarget, mode: OpenMode) -> Result<Opened, TermError> {
        let (session, warnings) = self.prepare(target)?;
        match mode {
            OpenMode::Background => {
                let created = self.ensure_background(&session)?;
                Ok(Opened { session, created, exec: None, warnings })
            }
            OpenMode::Switch => {
                let created = self.ensure_background(&session)?;
                let exec = self.zellij.command(&["action".into(), "switch-session".into(), session.clone()]);
                Ok(Opened { session, created, exec: Some(exec), warnings })
            }
            OpenMode::Attach => {
                let created = match self.session(&session)? {
                    Some(s) if !s.exited => false,
                    Some(_) => {
                        let _ = self.z(&["delete-session", "--force", &session], true)?;
                        true
                    }
                    None => true,
                };
                let kdl = self.kdl_path(&session).to_string_lossy().into_owned();
                let exec =
                    self.zellij.command(&["-c".into(), kdl, "attach".into(), "--create".into(), session.clone()]);
                Ok(Opened { session, created, exec: Some(exec), warnings })
            }
        }
    }

    fn has_session(&self, name: &str) -> Result<bool, TermError> {
        Ok(self.session(name)?.is_some())
    }

    fn kill_session(&self, name: &str) -> Result<(), TermError> {
        // only sessions t3code-nvim made: its prefix, and its own session file
        if !name.starts_with(&self.prefix()) {
            return Err(TermError(format!("{name} is not a t3code-nvim terminal session")));
        }
        let live = self.session(name)?;
        if self.meta(name).is_none() {
            // killed meanwhile (the daemon's lifecycle and a prune can race): nothing to do
            return match live {
                None => Ok(()),
                Some(_) => Err(TermError(format!("{name} is not a t3code-nvim terminal session"))),
            };
        }
        if let Some(s) = live {
            if !s.exited {
                let _ = self.z(&["kill-session", name], true)?;
            }
            let _ = self.z(&["delete-session", "--force", name], true)?;
        }
        self.forget(name);
        Ok(())
    }

    fn list_sessions(&self) -> Result<Vec<SessionInfo>, TermError> {
        let prefix = self.prefix();
        Ok(self.all_sessions()?.into_iter().filter(|s| s.name.starts_with(&prefix)).collect())
    }
}

/// `zellij list-sessions --no-formatting` lines: `name [Created …] (EXITED - attach to
/// resurrect)`, optionally ` (current)`.
pub fn parse_sessions(out: &str) -> Vec<SessionInfo> {
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| {
            let name = match l.find(" [Created") {
                Some(i) => &l[..i],
                None => l.split_whitespace().next().unwrap_or(l),
            };
            SessionInfo { name: name.to_string(), exited: l.contains("EXITED") }
        })
        .collect()
}

/// Where your Zellij config may be, in Zellij's order: `$ZELLIJ_CONFIG_FILE`,
/// `$ZELLIJ_CONFIG_DIR/config.kdl`, `$XDG_CONFIG_HOME/zellij/config.kdl` (else
/// `~/.config/zellij/config.kdl`), then the system one. `var` reads a variable.
pub fn user_config_candidates(var: impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let var = |k: &str| var(k).filter(|v| !v.is_empty());
    let mut out = vec![];
    if let Some(f) = var("ZELLIJ_CONFIG_FILE") {
        out.push(PathBuf::from(f));
    }
    if let Some(d) = var("ZELLIJ_CONFIG_DIR") {
        out.push(PathBuf::from(d).join("config.kdl"));
    }
    match var("XDG_CONFIG_HOME") {
        Some(x) => out.push(PathBuf::from(x).join("zellij/config.kdl")),
        None => {
            if let Some(h) = var("HOME") {
                out.push(PathBuf::from(h).join(".config/zellij/config.kdl"));
            }
        }
    }
    out.push(PathBuf::from("/etc/zellij/config.kdl"));
    out
}

/// The config file `zellij setup --check` reports (`[LOOKING FOR CONFIG FILE FROM]: "…"`).
pub fn parse_setup_check(text: &str) -> Option<PathBuf> {
    let line = text.lines().find(|l| l.contains("[LOOKING FOR CONFIG FILE FROM]"))?;
    let q = line.split('"').nth(1)?;
    (!q.is_empty()).then(|| PathBuf::from(q))
}

/// Your Zellij config: the first candidate that exists, else what `zellij setup --check`
/// names (if it exists), else `None` (a minimal config: Zellij's defaults).
pub fn find_user_config(var: impl Fn(&str) -> Option<String>, zellij: &dyn ZellijCli) -> Option<PathBuf> {
    if let Some(p) = user_config_candidates(var).into_iter().find(|p| p.is_file()) {
        return Some(p);
    }
    let (_, out, _) = zellij.run(&["setup".into(), "--check".into()], true).ok()?;
    parse_setup_check(&out).filter(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use t3code_nvim_model::Env;

    /// Records calls; `list-sessions` answers from `sessions`.
    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<Vec<String>>>,
        sessions: Mutex<Vec<SessionInfo>>,
    }

    impl ZellijCli for Fake {
        fn run(&self, args: &[String], scrub: bool) -> std::io::Result<(bool, String, String)> {
            assert!(scrub, "host calls act from outside any session: {args:?}");
            self.calls.lock().unwrap().push(args.to_vec());
            let mut ss = self.sessions.lock().unwrap();
            match args[0].as_str() {
                "list-sessions" if ss.is_empty() => {
                    Ok((false, String::new(), "No active zellij sessions found.".into()))
                }
                "list-sessions" => Ok((
                    true,
                    ss.iter()
                        .map(|s| {
                            format!(
                                "{} [Created 1s ago]{}\n",
                                s.name,
                                if s.exited { " (EXITED - attach to resurrect)" } else { "" }
                            )
                        })
                        .collect(),
                    String::new(),
                )),
                "-c" => {
                    ss.push(SessionInfo { name: args.last().unwrap().clone(), exited: false });
                    Ok((true, String::new(), String::new()))
                }
                "kill-session" => {
                    ss.iter_mut().filter(|s| s.name == args[1]).for_each(|s| s.exited = true);
                    Ok((true, String::new(), String::new()))
                }
                "delete-session" => {
                    ss.retain(|s| s.name != args[2]);
                    Ok((true, String::new(), String::new()))
                }
                _ => Ok((true, String::new(), String::new())),
            }
        }
    }

    fn host(dir: &Path, user: Option<PathBuf>) -> ZellijSessionHost<Fake> {
        ZellijSessionHost {
            zellij: Fake::default(),
            cache_dir: dir.into(),
            t3code_nvim_exe: "/bin/t3code-nvim".into(),
            user_config: user,
            prefix: "t3nt-".into(),
        }
    }

    fn target() -> TermTarget {
        TermTarget {
            key: ThreadKey::new("E1", "t1").unwrap(),
            env: Env { id: "E1".into(), label: "box".into(), local: true },
            cwd: Some("/w".into()),
            label: "a thread".into(),
            vars: vec![],
        }
    }

    fn calls(h: &ZellijSessionHost<Fake>) -> Vec<String> {
        h.zellij.calls.lock().unwrap().iter().map(|c| c.join(" ")).collect()
    }

    #[test]
    fn background_writes_the_files_and_creates_once() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("config.kdl");
        std::fs::write(&user, "default_shell \"zsh\"\ntheme \"t\"\n").unwrap();
        let h = host(dir.path(), Some(user));
        let o = h.open_session(&target(), OpenMode::Background).unwrap();
        let s = format!("t3nt-box-{}", target().tag());
        assert_eq!(o, Opened { session: s.clone(), created: true, exec: None, warnings: vec![] });
        let kdl = std::fs::read_to_string(h.kdl_path(&s)).unwrap();
        assert!(kdl.contains("theme \"t\"\n") && !kdl.contains("\"zsh\""), "{kdl}");
        assert!(kdl.ends_with(&format!("default_shell \"{}\"\n", h.script_path(&s).display())), "{kdl}");
        let sh = h.script_path(&s);
        assert_eq!(std::fs::metadata(&sh).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(sh.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(std::fs::read_to_string(&sh)
            .unwrap()
            .contains("/bin/t3code-nvim term --key=E1:t1 --machine=box --local --cwd=/w"));
        assert_eq!(h.meta(&s).unwrap().key, target().key);
        assert_eq!(
            calls(&h),
            vec![
                "list-sessions --no-formatting".to_string(),
                format!("-c {} attach --create-background {s}", h.kdl_path(&s).display())
            ]
        );
        // again: the files are regenerated, nothing is created
        std::fs::write(h.script_path(&s), "edited").unwrap();
        let o = h.open_session(&target(), OpenMode::Background).unwrap();
        assert!(!o.created);
        assert!(std::fs::read_to_string(h.script_path(&s)).unwrap().starts_with("#!/bin/sh"), "regenerated");
        assert_eq!(calls(&h).len(), 3);
        assert_eq!(h.sessions_of(&target().key), vec![s]);
    }

    #[test]
    fn switch_and_attach() {
        let dir = tempfile::tempdir().unwrap();
        let h = host(dir.path(), None);
        let o = h.open_session(&target(), OpenMode::Switch).unwrap();
        assert_eq!(o.exec.unwrap().args, ["action", "switch-session", o.session.as_str()]);
        assert!(std::fs::read_to_string(h.kdl_path(&o.session)).unwrap().contains("no Zellij config found"));
        // outside zellij: one attach --create to exec, nothing run but the listing
        let dir = tempfile::tempdir().unwrap();
        let h = host(dir.path(), None);
        let o = h.open_session(&target(), OpenMode::Attach).unwrap();
        assert!(o.created);
        let kdl = h.kdl_path(&o.session).display().to_string();
        assert_eq!(o.exec.unwrap().args, ["-c", kdl.as_str(), "attach", "--create", o.session.as_str()]);
        assert_eq!(calls(&h), vec!["list-sessions --no-formatting"]);
    }

    #[test]
    fn an_exited_session_is_made_afresh() {
        let dir = tempfile::tempdir().unwrap();
        let h = host(dir.path(), None);
        let s = h.session_for(&target());
        h.zellij.sessions.lock().unwrap().push(SessionInfo { name: s.clone(), exited: true });
        let o = h.open_session(&target(), OpenMode::Background).unwrap();
        assert!(o.created);
        let c = calls(&h);
        assert_eq!(c[1], format!("delete-session --force {s}"));
        assert!(c[2].starts_with("-c "));
    }

    #[test]
    fn kill_lists_and_refuses_foreign_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let h = host(dir.path(), None);
        let o = h.open_session(&target(), OpenMode::Background).unwrap();
        h.zellij.sessions.lock().unwrap().push(SessionInfo { name: "quiet-cactus".into(), exited: false });
        assert_eq!(h.list_sessions().unwrap(), vec![SessionInfo { name: o.session.clone(), exited: false }]);
        assert!(h.kill_session("quiet-cactus").is_err());
        h.kill_session(&o.session).unwrap();
        assert!(!h.has_session(&o.session).unwrap());
        assert!(h.has_session("quiet-cactus").unwrap());
        assert!(
            !h.kdl_path(&o.session).exists() && !h.script_path(&o.session).exists() && h.meta(&o.session).is_none()
        );
        let c = calls(&h);
        assert!(
            c.contains(&format!("kill-session {}", o.session))
                && c.contains(&format!("delete-session --force {}", o.session))
        );
    }

    #[test]
    fn kill_needs_the_sessions_own_file() {
        let dir = tempfile::tempdir().unwrap();
        let h = host(dir.path(), None);
        // a session with t3code-nvim's prefix that t3code-nvim didn't make
        h.zellij.sessions.lock().unwrap().push(SessionInfo { name: "t3nt-other".into(), exited: false });
        assert!(h.kill_session("t3nt-other").is_err());
        // a meta file whose name and session disagree is not that session's
        let o = h.open_session(&target(), OpenMode::Background).unwrap();
        std::fs::copy(h.meta_path(&o.session), h.meta_path("t3nt-other")).unwrap();
        assert!(h.meta("t3nt-other").is_none());
        assert!(h.kill_session("t3nt-other").is_err());
        assert!(h.kill_session("t3nt-never-was").is_ok(), "already gone: nothing to do");
        assert_eq!(h.metas().iter().map(|m| m.session.clone()).collect::<Vec<_>>(), vec![o.session.clone()]);
        assert!(h.has_session("t3nt-other").unwrap(), "untouched");
        assert!(!calls(&h)
            .iter()
            .any(|c| c.contains("kill-session t3nt-other") || c.contains("delete-session --force t3nt-other")));
    }

    #[test]
    fn an_odd_prefix_names_and_filters_alike() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = host(dir.path(), None);
        h.prefix = " my very long/odd prefix ".into();
        let o = h.open_session(&target(), OpenMode::Background).unwrap();
        assert!(o.session.starts_with(&h.prefix()), "{} / {}", o.session, h.prefix());
        assert_eq!(h.list_sessions().unwrap().len(), 1);
        assert_eq!(h.metas().len(), 1);
        h.kill_session(&o.session).unwrap();
        assert!(h.list_sessions().unwrap().is_empty());
    }

    #[test]
    fn a_tag_collision_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let h = host(dir.path(), None);
        let o = h.open_session(&target(), OpenMode::Background).unwrap();
        let mut m = h.meta(&o.session).unwrap();
        m.key = ThreadKey::new("E1", "someone-else").unwrap();
        std::fs::write(h.meta_path(&o.session), serde_json::to_string(&m).unwrap()).unwrap();
        let e = h.open_session(&target(), OpenMode::Background).unwrap_err();
        assert!(e.0.contains("already belongs to E1:someone-else"), "{e}");
    }

    #[test]
    fn stale_files_go() {
        let dir = tempfile::tempdir().unwrap();
        let h = host(dir.path(), None);
        let o = h.open_session(&target(), OpenMode::Background).unwrap();
        assert!(h.forget_stale(&h.all_sessions().unwrap()).is_empty());
        assert_eq!(h.forget_stale(&[]), vec![o.session.clone()]);
        assert!(h.meta(&o.session).is_none() && !h.script_path(&o.session).exists());
    }

    #[test]
    fn writes_never_follow_a_planted_link() {
        let dir = tempfile::tempdir().unwrap();
        let h = host(dir.path(), None);
        let s = h.session_for(&target());
        std::fs::create_dir_all(dir.path().join("shell")).unwrap();
        std::fs::set_permissions(dir.path().join("shell"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "keep me").unwrap();
        std::os::unix::fs::symlink(&victim, h.script_path(&s).with_extension("sh.part")).unwrap();
        h.open_session(&target(), OpenMode::Background).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me");
        assert!(std::fs::read_to_string(h.script_path(&s)).unwrap().starts_with("#!/bin/sh"));
        assert_eq!(
            std::fs::metadata(dir.path().join("shell")).unwrap().permissions().mode() & 0o777,
            0o700,
            "tightened"
        );
    }

    #[test]
    fn a_clean_config_gives_no_warning() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("config.kdl");
        std::fs::write(&user, "theme \"t\"\n").unwrap();
        let h = host(dir.path(), Some(user.clone()));
        assert!(h.open_session(&target(), OpenMode::Background).unwrap().warnings.is_empty());
    }

    #[test]
    fn session_listing() {
        let out = "t3@box-1 [Created 3s ago] \nold [Created 2days ago] (EXITED - attach to resurrect)\nquiet-cactus [Created 3days 7h ago] (current)\n";
        assert_eq!(
            parse_sessions(out),
            vec![
                SessionInfo { name: "t3@box-1".into(), exited: false },
                SessionInfo { name: "old".into(), exited: true },
                SessionInfo { name: "quiet-cactus".into(), exited: false },
            ]
        );
    }

    #[test]
    fn config_candidates() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| pairs.iter().find(|(a, _)| *a == k).map(|(_, v)| v.to_string())
        };
        assert_eq!(
            user_config_candidates(env(&[("HOME", "/h")])),
            vec![PathBuf::from("/h/.config/zellij/config.kdl"), PathBuf::from("/etc/zellij/config.kdl")]
        );
        assert_eq!(
            user_config_candidates(env(&[
                ("HOME", "/h"),
                ("ZELLIJ_CONFIG_DIR", "/z"),
                ("XDG_CONFIG_HOME", "/x"),
                ("ZELLIJ_CONFIG_FILE", "/f.kdl")
            ]))[..3],
            [PathBuf::from("/f.kdl"), PathBuf::from("/z/config.kdl"), PathBuf::from("/x/zellij/config.kdl")]
        );
        let check = "[Version]: \"0.46.1\"\n[CONFIG DIR]: \"/home/u/.config/zellij\"\n[LOOKING FOR CONFIG FILE FROM]: \"/home/u/.config/zellij/config.kdl\"\n";
        assert_eq!(parse_setup_check(check), Some(PathBuf::from("/home/u/.config/zellij/config.kdl")));
        assert_eq!(parse_setup_check("nothing"), None);
    }
}

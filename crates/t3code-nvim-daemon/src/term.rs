//! Terminals: the daemon's side of `term.open` and of lifecycle decisions about terminal
//! sessions, over t3code-nvim-term's [`ZellijSessionHost`].
//!
//! - `Op::TermOpen` (from `term.open`): regenerate the thread's session files and create its
//!   Zellij session in the background ([`OpenMode::Background`]); the client switches to it.
//! - [`TermSink`] (the [`LifecycleSink`]): `Kill` or `Close` on a thread's
//!   [`Resource::TermSession`] kills and deletes its `t3@…` sessions and their files; `Keep`
//!   does nothing.
//! - The file watcher tells the hub which threads have a session ([`Terminals::threads`],
//!   from the session files), so the policy is only asked about real sessions.
//!
//! The daemon's own environment has no `ZELLIJ*` variables (it scrubs them at start), so the
//! sessions it creates are top-level ones; their shells inherit the daemon's environment.
use crate::inbox::LifecycleSink;
use crate::DaemonConfig;
use std::path::PathBuf;
use std::sync::Arc;
use t3code_nvim_lifecycle::{Action, DefaultPolicy, Resource, Verb};
use t3code_nvim_model::ThreadKey;
use t3code_nvim_term::{
    OpenMode, Opened, RealZellij, TermConfig, TermError, TermHost, TermTarget, ZellijCli, ZellijSessionHost,
};

/// What the daemon does with terminal sessions.
pub trait Terminals: Send + Sync {
    /// Make sure the thread's session runs (created in the background if needed).
    fn open(&self, target: &TermTarget) -> Result<Opened, TermError>;
    /// Kill and forget every session of the thread; the sessions killed (or why not).
    fn kill_thread(&self, key: &ThreadKey) -> Vec<Result<String, TermError>>;
    /// The threads that have a session (by t3code-nvim's session files).
    fn threads(&self) -> Vec<ThreadKey>;
    /// Where the session files live (watched for changes), if anywhere.
    fn registry(&self) -> Option<PathBuf>;
}

impl<Z: ZellijCli> Terminals for ZellijSessionHost<Z> {
    fn open(&self, target: &TermTarget) -> Result<Opened, TermError> {
        self.open_session(target, OpenMode::Background)
    }

    fn kill_thread(&self, key: &ThreadKey) -> Vec<Result<String, TermError>> {
        self.sessions_of(key).into_iter().map(|s| self.kill_session(&s).map(|()| s)).collect()
    }

    fn threads(&self) -> Vec<ThreadKey> {
        let mut keys: Vec<ThreadKey> = self.metas().into_iter().map(|m| m.key).collect();
        keys.sort_by_key(|k| k.to_string());
        keys.dedup();
        keys
    }

    fn registry(&self) -> Option<PathBuf> {
        Some(self.cache_dir.join("zellij"))
    }
}

/// No terminals (tests that don't want a real Zellij): opening fails, nothing is listed.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoTerminals;

impl Terminals for NoTerminals {
    fn open(&self, _target: &TermTarget) -> Result<Opened, TermError> {
        Err(TermError("terminals are off in this daemon".into()))
    }
    fn kill_thread(&self, _key: &ThreadKey) -> Vec<Result<String, TermError>> {
        vec![]
    }
    fn threads(&self) -> Vec<ThreadKey> {
        vec![]
    }
    fn registry(&self) -> Option<PathBuf> {
        None
    }
}

/// `t3code-nvim.toml`'s `[term]` (with `T3CODE_NVIM_TERM_PREFIX` over its prefix); problems are logged.
pub fn term_config(cfg: &DaemonConfig) -> TermConfig {
    let text = std::fs::read_to_string(&cfg.config_file).unwrap_or_default();
    let (c, problems) = TermConfig::parse(&text);
    for p in problems {
        crate::log!("{p}");
    }
    c.with_prefix_override(cfg.term_prefix.clone())
}

/// The session host the configuration asks for, running `t3code-nvim` at `exe` in its wrappers.
pub fn host_with<Z: ZellijCli>(cfg: &DaemonConfig, zellij: Z, exe: String) -> ZellijSessionHost<Z> {
    let user_config = t3code_nvim_term::host::find_user_config(|k| std::env::var(k).ok(), &zellij);
    ZellijSessionHost {
        zellij,
        cache_dir: cfg.cache_dir.clone(),
        t3code_nvim_exe: exe,
        user_config,
        prefix: term_config(cfg).prefix,
    }
}

/// The real host: `zellij` on `PATH`, this executable in the wrappers.
pub fn host(cfg: &DaemonConfig) -> ZellijSessionHost<RealZellij> {
    let exe = crate::client::daemon_program()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "t3code-nvim".into());
    host_with(cfg, RealZellij, exe)
}

/// The lifecycle sink: kills terminal sessions the policy says to.
pub struct TermSink(pub Arc<dyn Terminals>);

/// Whether the decisions for a thread kill its terminal session.
pub fn kills_session(actions: &[Action]) -> bool {
    actions.iter().any(|a| a.resource == Resource::TermSession && matches!(a.verb, Verb::Kill | Verb::Close))
}

impl LifecycleSink for TermSink {
    fn apply(&mut self, key: &ThreadKey, actions: &[Action]) {
        crate::log!("lifecycle {key} {actions:?}");
        if !kills_session(actions) {
            return;
        }
        // zellij calls take a moment: off the hub thread
        let (t, key) = (self.0.clone(), key.clone());
        let spawned = std::thread::Builder::new().name("t3code-nvim-term-kill".into()).spawn(move || {
            for r in t.kill_thread(&key) {
                match r {
                    Ok(s) => crate::log!("killed terminal session {s} ({key})"),
                    Err(e) => crate::log!("killing {key}'s terminal session: {e}"),
                }
            }
        });
        if let Err(e) = spawned {
            crate::log!("could not start a session kill: {e}");
        }
    }
}

/// `t3code-nvim.toml`'s `[lifecycle]` as the [`DefaultPolicy`] (its defaults when absent or broken,
/// with the problem returned to log or show).
pub fn lifecycle_policy_text(text: &str) -> (DefaultPolicy, Option<String>) {
    let table = match text.parse::<toml::Table>() {
        Ok(t) => t,
        Err(e) => return (DefaultPolicy::default(), Some(format!("t3code-nvim.toml: {e}"))),
    };
    let Some(l) = table.get("lifecycle") else { return (DefaultPolicy::default(), None) };
    match l.clone().try_into::<DefaultPolicy>() {
        Ok(p) => (p, None),
        Err(e) => (DefaultPolicy::default(), Some(format!("t3code-nvim.toml [lifecycle]: {e} (using the defaults)"))),
    }
}

/// [`lifecycle_policy_text`] of `cfg`'s `t3code-nvim.toml`, problems logged.
pub fn lifecycle_policy(cfg: &DaemonConfig) -> DefaultPolicy {
    let (p, problem) = lifecycle_policy_text(&std::fs::read_to_string(&cfg.config_file).unwrap_or_default());
    if let Some(m) = problem {
        crate::log!("{m}");
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_config() {
        assert_eq!(lifecycle_policy_text("").0, DefaultPolicy::default());
        let (p, e) = lifecycle_policy_text("[lifecycle]\non_manual_settle = \"keep\"\non_other_settle = \"kill\"\n");
        assert_eq!(e, None);
        assert_eq!(
            p,
            DefaultPolicy { on_manual_settle: Verb::Keep, on_auto_settle: Verb::Keep, on_other_settle: Verb::Kill }
        );
        let (p, e) = lifecycle_policy_text("[lifecycle]\non_manual_settle = \"nuke\"\n");
        assert_eq!(p, DefaultPolicy::default());
        assert!(e.unwrap().contains("[lifecycle]"));
        let (_, e) = lifecycle_policy_text("[lifecycle]\nonmanual = \"kill\"\n");
        assert!(e.is_some(), "a typo is reported, not ignored");
    }

    #[test]
    fn only_kill_and_close_kill() {
        let a = |verb| Action { resource: Resource::TermSession, verb };
        assert!(kills_session(&[a(Verb::Kill)]));
        assert!(kills_session(&[a(Verb::Close)]));
        assert!(!kills_session(&[a(Verb::Keep)]));
        assert!(!kills_session(&[Action { resource: Resource::NotifierPane, verb: Verb::Kill }]));
    }
}

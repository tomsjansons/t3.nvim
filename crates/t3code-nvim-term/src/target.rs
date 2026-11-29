//! [`TermTarget`]: the thread a terminal belongs to.
use serde::{Deserialize, Serialize};
use t3code_nvim_model::{Env, ThreadKey};

/// What a terminal opens: always a thread (§9.5), on that thread's machine, in its worktree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermTarget {
    /// The thread.
    pub key: ThreadKey,
    /// Its machine.
    pub env: Env,
    /// Where the shell starts: the thread's `worktreePath`, else its project's
    /// `workspaceRoot`; `None` for the home directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// What to call it (the thread's title), for messages and the session's files.
    #[serde(default)]
    pub label: String,
    /// Variables the shells get (`SSH_AUTH_SOCK` of the client that opened it), exported by
    /// the session's wrapper. Only names in [`TermTarget::PASSED`] are kept.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vars: Vec<(String, String)>,
}

impl TermTarget {
    /// The variables a client may hand its terminal sessions.
    pub const PASSED: &'static [&'static str] = &["SSH_AUTH_SOCK"];

    /// `vars` with what `get` says for each of [`TermTarget::PASSED`] (non-empty values only).
    pub fn passed_vars(get: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
        Self::PASSED.iter().filter_map(|k| get(k).filter(|v| !v.is_empty()).map(|v| (k.to_string(), v))).collect()
    }

    /// The cwd rule (§9.5): the worktree, else the project root; empty strings count as none.
    pub fn cwd_of(worktree: Option<&str>, project_root: Option<&str>) -> Option<String> {
        [worktree, project_root].into_iter().flatten().map(str::trim).find(|s| !s.is_empty()).map(String::from)
    }

    /// The thread's short tag (8 hex digits, as the list and notifier panes show it).
    pub fn tag(&self) -> String {
        self.key.tag()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cwd_is_the_worktree_else_the_project_root() {
        assert_eq!(TermTarget::cwd_of(Some("/w/t"), Some("/w")), Some("/w/t".into()));
        assert_eq!(TermTarget::cwd_of(None, Some("/w")), Some("/w".into()));
        assert_eq!(TermTarget::cwd_of(Some(""), Some("/w")), Some("/w".into()));
        assert_eq!(TermTarget::cwd_of(Some("  "), None), None);
        assert_eq!(TermTarget::cwd_of(None, None), None);
    }
}

//! `term.open`: the thread's terminal session.
//!
//! The hub knows the thread's machine and project from the list, and where it works (its
//! worktree, which T3's list leaves out) from its background reads (`crate::cwds`), so the
//! daemon usually opens the session without asking T3 again. A thread the hub doesn't know
//! that for yet (not listed, or changed since it was read) is read once (`t3_thread_read`). The daemon
//! runs [`Op::TermOpen`] (t3code-nvim-term's `ZellijSessionHost`, in the background); the reply names
//! the session, and the client switches to it (`zellij action switch-session`), since only the
//! client's own Zellij pane can move the client that is looking at it.
//!
//! The hub also keeps which threads have a session ([`crate::InputKind::TermSessions`]), so
//! lifecycle decisions about terminal sessions are made only for those.
use crate::calls::{Call, Reply, Then, TIMEOUT};
use crate::io::{ErrorInfo, Op};
use crate::Hub;
use chrono::TimeZone;
use serde_json::{json, Value};
use t3code_nvim_model::{obj, Get, Obj, ThreadKey};
use t3code_nvim_proto::response::TermOpened;
use t3code_nvim_proto::{ErrorKind, ProtoError};

impl<Tz: TimeZone> Hub<Tz> {
    /// The thread's current row, from its environment's last listing.
    pub(crate) fn listed_row(&self, key: &ThreadKey) -> Option<&Obj> {
        let e = self.envs.iter().find(|e| e.env.id == key.env())?;
        e.rows.iter().find(|r| r.st("threadId") == key.thread())
    }

    /// A project's root on an environment (from the projects cache).
    pub(crate) fn project_root(&self, env: &str, project: Option<&str>) -> Option<String> {
        let project = project?;
        let e = self.envs.iter().find(|e| e.env.id == env)?;
        e.projects.iter().find(|p| p.s("id") == Some(project)).and_then(|p| p.s("workspaceRoot")).map(String::from)
    }

    pub(crate) fn term_open(&mut self, reply: Reply, key: ThreadKey, ssh_auth_sock: Option<String>) {
        if !self.envs.iter().any(|e| e.env.id == key.env()) {
            return self.reply_err(&reply, ProtoError::new(ErrorKind::NotFound, format!("no machine {}", key.env())));
        }
        if let Some(row) = self.listed_row_with_cwd(&key) {
            return self.term_open_row(reply, key, ssh_auth_sock, &row);
        }
        let args = json!({"environmentId": key.env(), "threadId": key.thread(), "view": "activity",
                          "afterPosition": 0, "limit": 1, "maxCharsPerItem": 400});
        let env = key.env().to_string();
        self.request_call(reply, &env, "t3_thread_read", args, TIMEOUT, Then::TermRow { key, ssh_auth_sock });
    }

    /// `t3_thread_read`'s answer for the thread.
    pub(crate) fn term_read(&mut self, reply: Reply, key: ThreadKey, ssh_auth_sock: Option<String>, d: Obj) {
        self.remember_cwd(key.env(), &d, None);
        let row = obj(d.get("thread").cloned().unwrap_or(Value::Null));
        if row.s("threadId").is_none() {
            return self.reply_err(&reply, ProtoError::new(ErrorKind::NotFound, format!("no thread {key}")));
        }
        self.term_open_row(reply, key, ssh_auth_sock, &row);
    }

    fn term_open_row(&mut self, reply: Reply, key: ThreadKey, ssh_auth_sock: Option<String>, row: &Obj) {
        let env = self.env_of(key.env());
        let cwd = self.thread_cwd(&key, row);
        let title = row.s("title").unwrap_or("").to_string();
        self.op(
            Op::TermOpen { key: key.clone(), env, cwd, title, ssh_auth_sock: ssh_auth_sock.filter(|s| !s.is_empty()) },
            Call::Term { reply, key },
        );
    }

    /// Where the thread works: its worktree, else its project's root (§9.5).
    pub(crate) fn thread_cwd(&self, key: &ThreadKey, row: &Obj) -> Option<String> {
        let root = row.s("project_root").map(String::from).or_else(|| self.project_root(key.env(), row.s("projectId")));
        let cwd = [row.s("worktreePath"), root.as_deref()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|s| !s.is_empty())
            .map(String::from);
        cwd
    }

    pub(crate) fn term_opened(&mut self, reply: Reply, key: ThreadKey, result: Result<String, ErrorInfo>) {
        match result {
            Ok(out) => {
                let v: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
                let session = v.get("session").and_then(Value::as_str).unwrap_or(&out).to_string();
                let created = v.get("created").and_then(Value::as_bool).unwrap_or(false);
                self.life.term_keys.insert(key);
                let attach = format!("zellij attach {session}");
                self.reply_with(&reply, &TermOpened { session, created, attach });
            }
            Err(e) => self.reply_err(&reply, e.to_proto()),
        }
    }

    /// The daemon's list of threads with a terminal session.
    pub(crate) fn term_sessions(&mut self, keys: Vec<ThreadKey>) {
        self.life.term_keys = keys.into_iter().collect();
    }
}

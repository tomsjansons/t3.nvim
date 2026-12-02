//! `complete`: what the reply buffer can complete for a thread, read on the thread's machine.
//!
//! T3's MCP has no listing of a provider's skills or of a workspace's files, so the daemon
//! looks itself ([`Op::Complete`]): files under the thread's worktree (else its project root),
//! or the skills and slash commands its provider (the row's `providerInstanceId`) would find
//! there. The hub only resolves the thread's row and worktree, as `term.open` does.
use crate::calls::{Call, Reply, Then, TIMEOUT};
use crate::io::{ErrorInfo, Op};
use crate::Hub;
use chrono::TimeZone;
use serde_json::{json, Value};
use t3code_nvim_model::{obj, Get, Obj, ThreadKey};
use t3code_nvim_proto::request::CompleteWhat;
use t3code_nvim_proto::response::Completions;
use t3code_nvim_proto::{ErrorKind, ProtoError};

impl<Tz: TimeZone> Hub<Tz> {
    pub(crate) fn complete(&mut self, reply: Reply, key: ThreadKey, what: CompleteWhat) {
        if !self.envs.iter().any(|e| e.env.id == key.env()) {
            return self.reply_err(&reply, ProtoError::new(ErrorKind::NotFound, format!("no machine {}", key.env())));
        }
        if let Some(row) = self.listed_row_with_cwd(&key) {
            return self.complete_row(reply, key, what, &row);
        }
        let args = json!({"environmentId": key.env(), "threadId": key.thread(), "view": "activity",
                          "afterPosition": 0, "limit": 1, "maxCharsPerItem": 400});
        let env = key.env().to_string();
        self.request_call(reply, &env, "t3_thread_read", args, TIMEOUT, Then::CompleteRow { key, what });
    }

    /// `t3_thread_read`'s answer for the thread.
    pub(crate) fn complete_read(&mut self, reply: Reply, key: ThreadKey, what: CompleteWhat, d: Obj) {
        self.remember_cwd(key.env(), &d, None);
        let row = obj(d.get("thread").cloned().unwrap_or(Value::Null));
        if row.s("threadId").is_none() {
            return self.reply_err(&reply, ProtoError::new(ErrorKind::NotFound, format!("no thread {key}")));
        }
        self.complete_row(reply, key, what, &row);
    }

    fn complete_row(&mut self, reply: Reply, key: ThreadKey, what: CompleteWhat, row: &Obj) {
        let env = self.env_of(key.env());
        let cwd = self.thread_cwd(&key, row);
        let provider = row.s("providerInstanceId").or(row.s("provider")).map(String::from);
        self.op(Op::Complete { env, cwd, provider, what }, Call::Complete { reply });
    }

    pub(crate) fn completed(&mut self, reply: Reply, result: Result<String, ErrorInfo>) {
        match result.and_then(|out| {
            serde_json::from_str::<Completions>(&out)
                .map_err(|e| ErrorInfo::new(ErrorKind::T3, format!("complete: {e}")))
        }) {
            Ok(c) => self.reply_with(&reply, &c),
            Err(e) => self.reply_err(&reply, e.to_proto()),
        }
    }
}

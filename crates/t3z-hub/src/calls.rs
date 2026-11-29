//! Calls in flight: what each correlation id was for, and where its result goes.
use crate::io::{Effect, ErrorInfo, Lane, Op};
use crate::{ClientId, Corr, Hub};
use chrono::TimeZone;
use serde_json::Value;
use std::time::Duration;
use t3z_follow::ReadRequest;
use t3z_model::{Env, Obj, ThreadKey};
use t3z_proto::Id;

/// The default T3 call timeout.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(60);
/// `t3_thread_launch` can take a while (worktrees).
pub(crate) const LAUNCH_TIMEOUT: Duration = Duration::from_secs(120);

/// One step of an environment's list fetch.
#[derive(Clone, Debug)]
pub(crate) enum EnvStep {
    /// A page of `t3_project_list`.
    Projects,
    /// `t3_thread_list` with `allProjects`.
    List,
    /// An older server: one project's page.
    Legacy { n: i64 },
    /// An older server's thread: its last items, for `tail_state`.
    Tail { idx: usize },
}

/// A request waiting on T3: the client and request id to answer, and what to do next.
#[derive(Clone, Debug)]
pub(crate) struct Reply {
    pub client: ClientId,
    pub id: Id,
}

/// What a request's T3 call leads to.
#[derive(Clone, Debug)]
pub(crate) enum Then {
    /// Answer `{}`; optionally tell the client `info` about the key, refetch the env's list
    /// and poll the key's follower soon.
    Ack { key: Option<ThreadKey>, info: Option<String>, refetch: Option<String>, bump: bool },
    /// `questions`: the list came back; read each request in turn.
    QuestionsList { key: ThreadKey },
    /// `questions`: one request read; more to go.
    QuestionsRead { key: ThreadKey, current: String, rest: Vec<String>, done: Vec<t3z_proto::event::PendingRequest> },
    /// `projects`: pages so far.
    Projects { env: String, acc: Vec<Obj> },
    /// `launch`: answer with the new key.
    Launch { env: String },
}

/// What a correlation id was for.
#[derive(Clone, Debug)]
pub(crate) enum Call {
    /// A follower's read.
    FollowRead { key: ThreadKey, gen: u64, req: ReadRequest, lane: Lane },
    /// `thread.more`.
    More { reply: Reply, key: ThreadKey, after: i64, before: i64 },
    /// A step of an environment's list fetch.
    Env { env: String, job: u64, step: EnvStep },
    /// A row missing from a listing: is it settled, or gone?
    Confirm { env: String, key: ThreadKey },
    /// A request's call.
    Request { reply: Reply, tool: String, then: Then },
    /// `send` with files.
    SendFiles { reply: Reply, key: ThreadKey },
    /// An image fetch.
    Fetch { env: String, remote: String },
    /// `login`.
    Login { reply: Reply },
}

impl<Tz: TimeZone> Hub<Tz> {
    /// Emit a T3 call and remember what it was for.
    pub(crate) fn call_t3(&mut self, env: &str, tool: &str, args: Value, timeout: Duration, lane: Lane, call: Call) -> Corr {
        let corr = self.corr();
        self.calls.insert(corr, call);
        self.out.push(Effect::CallT3 { corr, env: env.to_string(), tool: tool.to_string(), args, timeout, lane });
        corr
    }

    /// Emit an op and remember what it was for.
    pub(crate) fn op(&mut self, op: Op, call: Call) -> Corr {
        let corr = self.corr();
        self.calls.insert(corr, call);
        self.out.push(Effect::Ops { corr, op });
        corr
    }

    /// A request's T3 call, on the interactive lane.
    pub(crate) fn request_call(&mut self, reply: Reply, env: &str, tool: &str, args: Value, timeout: Duration, then: Then) {
        let call = Call::Request { reply, tool: tool.to_string(), then };
        self.call_t3(env, tool, args, timeout, Lane::Interactive, call);
    }

    pub(crate) fn t3_result(&mut self, corr: Corr, result: Result<Obj, ErrorInfo>) {
        // unknown ids: answered twice, or from before a restart of whatever they were for
        let Some(call) = self.calls.remove(&corr) else { return };
        match call {
            Call::FollowRead { key, gen, req, lane } => self.follow_result(corr, key, gen, req, lane, result),
            Call::More { reply, key, after, before } => self.more_result(reply, key, after, before, result),
            Call::Env { env, job, step } => self.env_result(&env, job, step, result),
            Call::Confirm { env, key } => self.confirm_result(&env, key, result),
            Call::Request { reply, tool, then } => self.request_result(reply, tool, then, result),
            Call::SendFiles { .. } | Call::Fetch { .. } | Call::Login { .. } => {}
        }
    }

    pub(crate) fn ops_result(&mut self, corr: Corr, result: Result<String, ErrorInfo>) {
        let Some(call) = self.calls.remove(&corr) else { return };
        match call {
            Call::SendFiles { reply, key } => match result {
                Ok(msg) => {
                    self.bump(&key);
                    self.info(reply.client, Some(&key), msg);
                    self.reply_ok(&reply, crate::io::empty());
                }
                Err(e) => self.reply_err(&reply, e.to_proto()),
            },
            Call::Fetch { env, remote } => self.fetch_done(&env, &remote, result),
            Call::Login { reply } => match result {
                Ok(msg) => {
                    self.info(reply.client, None, msg);
                    self.reply_ok(&reply, crate::io::empty());
                }
                Err(e) => self.reply_err(&reply, e.to_proto()),
            },
            other => {
                // a T3 call answered as an op: put it back for its real answer
                self.calls.insert(corr, other);
            }
        }
    }

    pub(crate) fn ops_note(&mut self, corr: Corr, msg: String) {
        if let Some(Call::Login { reply }) = self.calls.get(&corr) {
            let client = reply.client;
            self.info(client, None, msg);
        }
    }
}

/// `environmentId` for list-level calls: none for this machine (as the board sent it).
pub(crate) fn list_env_arg(env: &Env) -> Value {
    if env.local {
        Value::Null
    } else {
        Value::from(env.id.clone())
    }
}

//! `questions`: a thread's pending requests, answered from what the hub read ahead of time.
//!
//! Reading them takes a `t3_pending_request` list and then a read per request, one after the
//! other: a few round trips (over the relay for a linked machine) before a form can open. So
//! every follower (background ones too) watches its transcript for open questions
//! (`user_input_request` items shown as asks, [`track_ask`]); when that set changes, the hub
//! reads the requests again once the poll is over and keeps them on the follower.
//!
//! A `questions` request is then answered at once from that copy when it has requests; while a
//! read is under way it waits for that read; otherwise (nothing follows the thread, the copy
//! is empty or the read failed) it reads them itself, as before. An `answer` drops its request
//! from the copy (all of it if the answer fails), and the transcript showing the question
//! answered reads them again.
use crate::calls::{Call, Reply, Then, TIMEOUT};
use crate::io::{ErrorInfo, Lane};
use crate::Hub;
use chrono::TimeZone;
use serde_json::json;
use std::collections::BTreeSet;
use t3code_nvim_follow::Phase;
use t3code_nvim_model::requests::{request_ids, request_questions};
use t3code_nvim_model::{Get, Obj, ThreadKey};
use t3code_nvim_proto::event::{PendingRequest, Questions};
use t3code_nvim_proto::Event;

/// Where a read of a thread's pending requests is.
#[derive(Clone, Debug)]
pub(crate) enum QStep {
    /// The list.
    List,
    /// Request `current`; `rest` to go (last first), `done` so far.
    Read { current: String, rest: Vec<String>, done: Vec<PendingRequest> },
}

/// The pending requests a follower keeps (see the module docs).
#[derive(Debug, Default)]
pub(crate) struct Pending {
    /// Open `user_input_request` items, by item id.
    pub asks: BTreeSet<String>,
    /// The requests as last read, while `asks` hasn't changed since; `None`: not read.
    pub read: Option<Vec<PendingRequest>>,
    /// `asks` changed: read again when the poll is over.
    pub stale: bool,
    /// The generation of the read in flight; a result for an older one is dropped.
    pub reading: Option<u64>,
    gen: u64,
    /// `questions` requests waiting for the read in flight.
    pub waiters: Vec<Reply>,
}

/// Keep `asks` to the questions the transcript shows open. Whether it changed.
pub(crate) fn track_ask(asks: &mut BTreeSet<String>, item: &serde_json::Value, phase: Phase) -> bool {
    if item.st("type") != "user_input_request" {
        return false;
    }
    let id = item.st("itemId");
    if id.is_empty() {
        return false;
    }
    match phase {
        Phase::Ask => asks.insert(id.to_string()),
        Phase::Final | Phase::AnsweredAsk => asks.remove(id),
    }
}

impl<Tz: TimeZone> Hub<Tz> {
    /// `questions{key}`.
    pub(crate) fn questions(&mut self, reply: Reply, key: ThreadKey) {
        if let Some(fl) = self.follows.get_mut(&key).filter(|f| !f.gone) {
            let q = &mut fl.questions;
            if let Some(reqs) = q.read.clone().filter(|r| !r.is_empty()) {
                return self.send_questions(&reply, key, reqs);
            }
            if q.reading.is_some() {
                q.waiters.push(reply);
                return;
            }
        }
        self.questions_live(reply, key);
    }

    /// Read the requests for this request alone (the way it always was).
    fn questions_live(&mut self, reply: Reply, key: ThreadKey) {
        let args = json!({"action": "list", "environmentId": key.env(), "threadId": key.thread()});
        let env = key.env().to_string();
        self.request_call(reply, &env, "t3_pending_request", args, TIMEOUT, Then::QuestionsList { key });
    }

    /// Answer a `questions` request with these requests and the thread's open secret cards.
    pub(crate) fn send_questions(&mut self, reply: &Reply, key: ThreadKey, requests: Vec<PendingRequest>) {
        let seq = self.seq(&key);
        let secrets = self.open_secrets(&key);
        let ev = Event::Questions(Questions { key, seq, requests, secrets });
        self.send_frame(reply.client, ev.to_frame(), true);
        self.reply_ok(reply, crate::io::empty());
    }

    /// A request's own read finished: keep it, unless the follower has (or is getting) a newer one.
    pub(crate) fn questions_read_live(&mut self, key: &ThreadKey, requests: &[PendingRequest]) {
        if let Some(fl) = self.follows.get_mut(key) {
            let q = &mut fl.questions;
            if q.read.is_none() && q.reading.is_none() && !q.stale && !q.asks.is_empty() {
                q.read = Some(requests.to_vec());
            }
        }
    }

    /// A follower's transcript item: track its open questions.
    pub(crate) fn questions_item(&mut self, key: &ThreadKey, item: &serde_json::Value, phase: Phase) {
        let Some(fl) = self.follows.get_mut(key) else { return };
        let q = &mut fl.questions;
        if track_ask(&mut q.asks, item, phase) {
            q.read = None;
            q.stale = true;
        }
    }

    /// A follower's poll is over: read the requests again if its questions changed.
    pub(crate) fn questions_poll_done(&mut self, key: &ThreadKey) {
        let Some(fl) = self.follows.get_mut(key) else { return };
        let q = &mut fl.questions;
        if !q.stale {
            return;
        }
        q.stale = false;
        q.gen += 1;
        if q.asks.is_empty() {
            q.read = Some(vec![]);
            q.reading = None;
            let waiters = std::mem::take(&mut q.waiters);
            for w in waiters {
                self.questions_live(w, key.clone());
            }
            return;
        }
        let gen = q.gen;
        q.reading = Some(gen);
        self.questions_step(key, gen, QStep::List);
    }

    fn questions_step(&mut self, key: &ThreadKey, gen: u64, step: QStep) {
        let (action, rid) = match &step {
            QStep::List => ("list", None),
            QStep::Read { current, .. } => ("read", Some(current.clone())),
        };
        let mut args = json!({"action": action, "environmentId": key.env(), "threadId": key.thread()});
        if let Some(r) = rid {
            args["requestId"] = r.into();
        }
        // someone is waiting: don't queue behind polls
        let waiting = self.follows.get(key).is_some_and(|f| !f.questions.waiters.is_empty());
        let lane = if waiting { Lane::Interactive } else { Lane::Poll };
        let call = Call::Questions { key: key.clone(), gen, step };
        self.call_t3(key.env(), "t3_pending_request", args, TIMEOUT, lane, call);
    }

    pub(crate) fn questions_result(&mut self, key: ThreadKey, gen: u64, step: QStep, result: Result<Obj, ErrorInfo>) {
        let Some(fl) = self.follows.get_mut(&key) else { return };
        if fl.questions.reading != Some(gen) {
            return; // superseded
        }
        let d = match result {
            Ok(d) if !self.timers.shutting_down => d,
            failed => {
                let q = &mut self.follows.get_mut(&key).expect("checked above").questions;
                q.reading = None;
                let waiters = std::mem::take(&mut q.waiters);
                for w in waiters {
                    match &failed {
                        Err(_) => self.questions_live(w, key.clone()),
                        Ok(_) => self.reply_err(&w, crate::requests::shutting_down()),
                    }
                }
                return;
            }
        };
        let (mut rest, done) = match step {
            QStep::List => {
                let mut ids = request_ids(&d);
                ids.reverse();
                (ids, vec![])
            }
            QStep::Read { current, rest, mut done } => {
                done.push(PendingRequest { request_id: current, questions: request_questions(&d) });
                (rest, done)
            }
        };
        match rest.pop() {
            Some(current) => self.questions_step(&key, gen, QStep::Read { current, rest, done }),
            None => {
                let q = &mut self.follows.get_mut(&key).expect("checked above").questions;
                q.reading = None;
                q.read = Some(done.clone());
                let waiters = std::mem::take(&mut q.waiters);
                for w in waiters {
                    if done.is_empty() {
                        self.questions_live(w, key.clone());
                    } else {
                        self.send_questions(&w, key.clone(), done.clone());
                    }
                }
            }
        }
    }

    /// `answer` went out for `request_id`: it isn't pending any more.
    pub(crate) fn questions_answered(&mut self, key: &ThreadKey, request_id: &str) {
        if let Some(reqs) = self.follows.get_mut(key).and_then(|f| f.questions.read.as_mut()) {
            reqs.retain(|r| r.request_id != request_id);
        }
    }

    /// An `answer` failed: what was read may be wrong; read it again next time.
    pub(crate) fn questions_forget(&mut self, key: &ThreadKey) {
        if let Some(fl) = self.follows.get_mut(key) {
            fl.questions.read = None;
        }
    }
}

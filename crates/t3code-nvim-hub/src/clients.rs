//! Connections: the hello rules (via `t3code_nvim_proto::Session`), roles, and the bounded outgoing
//! queue.
//!
//! The hub can't see sockets, so it counts what it queued per client and the daemon reports
//! what it wrote ([`crate::InputKind::ClientDrained`]). Past the soft limits the client's
//! streams (list, chats, osc) are dropped and it gets `reset{}` (no key): it re-subscribes when
//! it has caught up. Replies are always queued; past the hard limits the client is
//! disconnected.
use crate::calls::Reply;
use crate::io::Effect;
use crate::list::ListView;
use crate::{ClientId, Hub};
use chrono::TimeZone;
use serde_json::Value;
use std::collections::BTreeMap;
use t3code_nvim_model::ThreadKey;
use t3code_nvim_proto::event::{KeySeq, Message, Reset};
use t3code_nvim_proto::request::Role;
use t3code_nvim_proto::{Accept, Event, Frame, Hello, ProtoError, Session};

/// One subscription to a chat.
#[derive(Clone, Debug, Default)]
pub(crate) struct Sub {
    /// Reasoning shown.
    pub verbose: bool,
    /// Where `thread.more` goes on from: the lowest position this client has.
    pub more_before: Option<i64>,
}

/// One connection.
#[derive(Debug)]
pub(crate) struct Client {
    pub session: Session,
    pub queued_frames: u64,
    pub queued_bytes: u64,
    /// A disconnect was asked for; nothing more is sent.
    pub closing: bool,
    pub list: Option<ListView>,
    pub threads: BTreeMap<ThreadKey, Sub>,
    /// `viewing`: the key on screen and whether its window has focus.
    pub viewing: Option<ThreadKey>,
    pub focused: bool,
    /// The last `seq` sent per key (since its last reset), so a resume never goes back.
    pub last_seq: std::collections::HashMap<String, u64>,
}

impl Client {
    fn new(version: &str) -> Client {
        Client {
            session: Session::new(version),
            queued_frames: 0,
            queued_bytes: 0,
            closing: false,
            list: None,
            threads: BTreeMap::new(),
            viewing: None,
            focused: false,
            last_seq: Default::default(),
        }
    }

    /// The accepted hello.
    pub fn hello(&self) -> Option<&Hello> {
        self.session.hello()
    }

    /// Its role, once greeted.
    pub fn role(&self) -> Option<Role> {
        self.hello().map(|h| h.role)
    }
}

impl<Tz: TimeZone> Hub<Tz> {
    pub(crate) fn client_connected(&mut self, client: ClientId) {
        let c = Client::new(&self.cfg.version);
        self.clients.insert(client, c);
        self.update_idle();
    }

    pub(crate) fn client_frame(&mut self, client: ClientId, frame: Frame) {
        // a frame for a connection the hub doesn't know (never connected, or already gone)
        let Some(c) = self.clients.get_mut(&client) else { return };
        if c.closing {
            return;
        }
        match c.session.accept(frame) {
            Accept::Ignore => {}
            Accept::Reply(f) => drop(self.send_frame(client, f, true)),
            Accept::Call { id, req } => self.request(Reply { client, id }, req),
        }
    }

    pub(crate) fn client_drained(&mut self, client: ClientId, frames: u64, bytes: u64) {
        if let Some(c) = self.clients.get_mut(&client) {
            c.queued_frames = c.queued_frames.saturating_sub(frames);
            c.queued_bytes = c.queued_bytes.saturating_sub(bytes);
        }
    }

    pub(crate) fn client_gone(&mut self, client: ClientId) {
        if self.clients.contains_key(&client) {
            self.drop_streams(client);
        }
        self.clients.remove(&client);
        self.osc_forget_client(client);
        // replies still in flight for it are dropped when they come back (send_frame)
        self.update_idle();
        // its Zellij pane no longer needs a tab state, unless another client is in it
        let panes: std::collections::HashSet<u32> =
            self.clients.values().filter_map(|c| c.hello()?.zellij.as_ref().map(|z| z.pane_id)).collect();
        self.pane_active.retain(|p, _| panes.contains(p));
        self.refresh_seen();
        self.refresh_context();
    }

    /// Stop every stream to a client: its list subscription, its chats (a pane's OSC role
    /// stays: it is the pane's whole purpose, and it re-syncs on reconnect).
    pub(crate) fn drop_streams(&mut self, client: ClientId) {
        let Some(c) = self.clients.get_mut(&client) else { return };
        c.list = None;
        let keys: Vec<ThreadKey> = std::mem::take(&mut c.threads).into_keys().collect();
        for k in keys {
            self.unsubscribe(client, &k);
        }
    }

    /// Queue a frame for a client. `force` frames (replies, resets) skip the soft limit.
    /// Returns whether it was queued.
    pub(crate) fn send_frame(&mut self, client: ClientId, frame: Frame, force: bool) -> bool {
        let limits = self.cfg.queue;
        let Some(c) = self.clients.get_mut(&client) else { return false };
        if c.closing {
            return false;
        }
        let over_soft = c.queued_frames >= limits.frames || c.queued_bytes >= limits.bytes;
        if over_soft && !force {
            self.overflow(client);
            return false;
        }
        let bytes = serde_json::to_string(&frame).map(|s| s.len() as u64).unwrap_or(0);
        let c = self.clients.get_mut(&client).expect("checked above");
        let hard = c.queued_frames >= limits.frames * limits.hard_factor || c.queued_bytes >= limits.bytes * limits.hard_factor;
        if hard {
            c.closing = true;
            self.drop_streams(client);
            self.out.push(Effect::Disconnect { client });
            self.update_idle();
            return false;
        }
        c.queued_frames += 1;
        c.queued_bytes += bytes;
        note_seq(&mut c.last_seq, &frame);
        self.out.push(Effect::Send { client, frame });
        true
    }

    /// The client fell behind: drop its streams, tell it to start over.
    fn overflow(&mut self, client: ClientId) {
        self.drop_streams(client);
        let reset = Event::Reset(Reset { key: None, seq: None }).to_frame();
        self.send_frame(client, reset, true);
    }

    /// A stream event (subject to the queue limit).
    pub(crate) fn notify(&mut self, client: ClientId, ev: Event) -> bool {
        self.send_frame(client, ev.to_frame(), false)
    }

    pub(crate) fn reply_ok(&mut self, r: &Reply, result: Value) {
        self.send_frame(r.client, Frame::ok(r.id.clone(), result), true);
    }

    pub(crate) fn reply_with<T: serde::Serialize>(&mut self, r: &Reply, result: &T) {
        let v = serde_json::to_value(result).unwrap_or(Value::Null);
        self.reply_ok(r, v);
    }

    pub(crate) fn reply_err(&mut self, r: &Reply, e: ProtoError) {
        self.send_frame(r.client, Frame::err(Some(r.id.clone()), e), true);
    }

    /// An `info` for one client, about a key or none.
    pub(crate) fn info(&mut self, client: ClientId, key: Option<&ThreadKey>, msg: String) {
        let seq = key.map(|k| self.seq(k));
        let ev = Event::Info(Message { key: key.cloned(), seq, msg, code: None, tool: None });
        self.send_frame(client, ev.to_frame(), true);
    }

    /// The user jumped to a thread from the inbox: `focus` goes to `main`.
    pub(crate) fn focus(&mut self, key: &ThreadKey) {
        let mains: Vec<ClientId> =
            self.clients.iter().filter(|(_, c)| c.role() == Some(Role::Main)).map(|(id, _)| *id).collect();
        if mains.is_empty() {
            return;
        }
        let seq = self.seq(key);
        for c in mains {
            self.send_frame(c, Event::Focus(KeySeq { key: key.clone(), seq }).to_frame(), true);
        }
    }
}

/// Remember the key and seq of a notification sent; a reset restarts its key (or every key).
fn note_seq(last: &mut std::collections::HashMap<String, u64>, f: &Frame) {
    let Frame::Notification { method, params: Some(p) } = f else { return };
    let key = p.get("key").and_then(|k| k.as_str());
    if method == "reset" {
        match key {
            Some(k) => drop(last.remove(k)),
            None => last.clear(),
        }
        return;
    }
    if let (Some(k), Some(s)) = (key, p.get("seq").and_then(|s| s.as_u64())) {
        let e = last.entry(k.to_string()).or_insert(0);
        *e = (*e).max(s);
    }
}

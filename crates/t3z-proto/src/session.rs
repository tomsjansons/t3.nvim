//! Connection rules (server side) and request-id correlation (client side).
//!
//! [`Session`] applies the handshake to each incoming frame: `hello` first and only once, with a
//! matching protocol and version; unknown methods and bad params get an error reply and the
//! connection stays open. [`Pending`] hands out request ids and matches responses back to
//! whatever the caller was waiting with.
use crate::error::{ErrorKind, ProtoError};
use crate::frame::{Frame, Id};
use crate::request::{Hello, Request};
use crate::PROTOCOL_VERSION;
use std::collections::HashMap;

/// What to do with one incoming frame.
#[derive(Clone, Debug, PartialEq)]
pub enum Accept {
    /// A valid call: handle it and answer `id`.
    Call {
        /// To answer.
        id: Id,
        /// The call.
        req: Request,
    },
    /// Send this error response back; the connection stays open.
    Reply(Frame),
    /// Nothing to do (a notification or a response from a client).
    Ignore,
}

/// One connection's handshake state.
#[derive(Clone, Debug)]
pub struct Session {
    version: String,
    hello: Option<Hello>,
}

impl Session {
    /// A new connection to a daemon of this t3z version.
    pub fn new(daemon_version: impl Into<String>) -> Session {
        Session { version: daemon_version.into(), hello: None }
    }

    /// The client's hello, once it has said it.
    pub fn hello(&self) -> Option<&Hello> {
        self.hello.as_ref()
    }

    /// Check a frame against the rules: the first frame must be a valid `hello` (anything else
    /// is `bad_request`; a protocol or version mismatch is `version` and the client stays
    /// un-greeted); a second `hello` is `bad_request`; unknown methods and bad params are
    /// `bad_request`.
    pub fn accept(&mut self, f: Frame) -> Accept {
        let Frame::Request { id, method, params } = f else { return Accept::Ignore };
        let refuse = |e: ProtoError| Accept::Reply(Frame::err(Some(id.clone()), e));
        let req = match Request::parse(&method, params) {
            Ok(r) => r,
            Err(_) if self.hello.is_none() && method != "hello" => {
                return refuse(ProtoError::bad_request("hello must be the first frame"))
            }
            Err(e) => return refuse(e),
        };
        match (&req, &self.hello) {
            (Request::Hello(h), None) => {
                if let Err(e) = check_hello(h, &self.version) {
                    return refuse(e);
                }
                self.hello = Some(h.clone());
            }
            (Request::Hello(_), Some(_)) => return refuse(ProtoError::bad_request("hello was already said")),
            (_, None) => return refuse(ProtoError::bad_request("hello must be the first frame")),
            _ => {}
        }
        Accept::Call { id, req }
    }
}

/// A hello's protocol and version against the daemon's: mismatches are `version` errors, which
/// tell the client to replace the daemon (`shutdown{graceful}`, respawn).
pub fn check_hello(h: &Hello, daemon_version: &str) -> Result<(), ProtoError> {
    if h.protocol != PROTOCOL_VERSION {
        return Err(ProtoError::new(
            ErrorKind::Version,
            format!("protocol {} here, client speaks {}", PROTOCOL_VERSION, h.protocol),
        ));
    }
    if h.version != daemon_version {
        return Err(ProtoError::new(
            ErrorKind::Version,
            format!("daemon is t3z {daemon_version}, client is {}", h.version),
        ));
    }
    Ok(())
}

/// Request ids in flight, each with what the caller wants back when the answer comes.
#[derive(Debug)]
pub struct Pending<T> {
    next: i64,
    waiting: HashMap<Id, T>,
}

impl<T> Default for Pending<T> {
    fn default() -> Self {
        Pending::new()
    }
}

impl<T> Pending<T> {
    /// No calls in flight; ids start at 1.
    pub fn new() -> Pending<T> {
        Pending { next: 1, waiting: HashMap::new() }
    }

    /// A fresh id for a call, remembering `t` until its response.
    pub fn start(&mut self, t: T) -> Id {
        let id = Id::Num(self.next);
        self.next += 1;
        self.waiting.insert(id.clone(), t);
        id
    }

    /// A request frame for `req` with a fresh id.
    pub fn call(&mut self, req: &Request, t: T) -> Frame {
        let id = self.start(t);
        req.to_frame(id)
    }

    /// Match a response: what was waiting on its id, and its outcome. `None` for frames that
    /// aren't responses, or answer nothing in flight (unknown or already answered ids).
    pub fn resolve(&mut self, f: &Frame) -> Option<(T, Result<serde_json::Value, ProtoError>)> {
        let Frame::Response { id: Some(id), outcome } = f else { return None };
        let t = self.waiting.remove(id)?;
        Some((t, outcome.clone().map_err(|e| ProtoError::from_rpc(&e))))
    }

    /// Calls in flight.
    pub fn len(&self) -> usize {
        self.waiting.len()
    }

    /// No calls in flight.
    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    /// Give up on everything in flight (the connection dropped).
    pub fn drain(&mut self) -> Vec<T> {
        self.waiting.drain().map(|(_, t)| t).collect()
    }
}

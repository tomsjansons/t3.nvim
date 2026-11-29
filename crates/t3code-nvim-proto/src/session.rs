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

/// Where a connection is in the handshake.
#[derive(Clone, Debug)]
enum Stage {
    /// No hello yet.
    Fresh,
    /// The hello was refused for a protocol or version mismatch. The client may still ask for
    /// `status` and send `shutdown`, so a newer client can replace an older daemon (rev 3 I5).
    Mismatched(Hello),
    /// Greeted.
    Ready(Hello),
}

/// One connection's handshake state.
#[derive(Clone, Debug)]
pub struct Session {
    version: String,
    stage: Stage,
}

impl Session {
    /// A new connection to a daemon of this t3code-nvim version.
    pub fn new(daemon_version: impl Into<String>) -> Session {
        Session { version: daemon_version.into(), stage: Stage::Fresh }
    }

    /// The client's hello, once it has been accepted.
    pub fn hello(&self) -> Option<&Hello> {
        match &self.stage {
            Stage::Ready(h) => Some(h),
            _ => None,
        }
    }

    /// The client's hello, when it was refused for a version mismatch.
    pub fn mismatched(&self) -> Option<&Hello> {
        match &self.stage {
            Stage::Mismatched(h) => Some(h),
            _ => None,
        }
    }

    /// Check a frame against the rules:
    /// - the first frame must be a valid `hello`; anything else is `bad_request`;
    /// - a protocol or version mismatch is `version`, and the connection becomes *mismatched*:
    ///   only `status`, `shutdown` and another `hello` are accepted, anything else is `version`;
    /// - a second `hello` once greeted is `bad_request`;
    /// - unknown methods and bad params are `bad_request` (the connection stays open).
    pub fn accept(&mut self, f: Frame) -> Accept {
        let Frame::Request { id, method, params } = f else { return Accept::Ignore };
        let refuse = |e: ProtoError| Accept::Reply(Frame::err(Some(id.clone()), e));
        let first = || ProtoError::bad_request("hello must be the first frame");
        let req = match Request::parse(&method, params) {
            Ok(r) => r,
            Err(_) if matches!(self.stage, Stage::Fresh) && method != "hello" => return refuse(first()),
            Err(e) => return refuse(e),
        };
        match (&req, &self.stage) {
            (Request::Hello(h), Stage::Fresh | Stage::Mismatched(_)) => match check_hello(h, &self.version) {
                Ok(()) => self.stage = Stage::Ready(h.clone()),
                Err(e) => {
                    self.stage = Stage::Mismatched(h.clone());
                    return refuse(e);
                }
            },
            (Request::Hello(_), Stage::Ready(_)) => return refuse(ProtoError::bad_request("hello was already said")),
            (_, Stage::Fresh) => return refuse(first()),
            (Request::Shutdown(_) | Request::Status(_), Stage::Mismatched(_)) => {}
            (_, Stage::Mismatched(_)) => {
                return refuse(ProtoError::new(
                    ErrorKind::Version,
                    "client and daemon versions differ: only status and shutdown are allowed",
                ))
            }
            (_, Stage::Ready(_)) => {}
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
            format!("daemon is t3code-nvim {daemon_version}, client is {}", h.version),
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

    /// An error response with `id: null`: the daemon couldn't read one of our frames (bad
    /// JSON, oversize) and can't say which. Not matched to any call; callers usually log it or
    /// fail every call in flight.
    pub fn unaddressed(f: &Frame) -> Option<ProtoError> {
        match f {
            Frame::Response { id: None, outcome: Err(e) } => Some(ProtoError::from_rpc(e)),
            _ => None,
        }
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

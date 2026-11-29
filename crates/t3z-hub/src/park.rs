//! Requests that need the environment list wait for it.
//!
//! Until the first [`crate::InputKind::EnvsLoaded`] the hub can't tell this machine from a
//! linked one (a key's env reads as linked), so a `send` with files would take the SSH path and
//! a follower would poll at the remote rate. Requests that depend on the environment are parked
//! instead, for at most [`PARK_LIMIT`]:
//! - `EnvsLoaded` runs them;
//! - `EnvsFailed` (the daemon couldn't read the list: not signed in, T3 down) answers them with
//!   that error, and later ones get it at once until a list loads;
//! - past the limit they are answered `transport` "the environments aren't known yet".
//!
//! `EnvsFailed` also tells the user: an `error` event (code `need_login` or `transport`) goes to
//! `main`, `inbox` and `cli` clients when the failure changes, and to such a client when it says
//! hello while it lasts. `status` reports `signed_in: false` while T3 refuses the token.
use crate::calls::Reply;
use crate::io::ErrorInfo;
use crate::Hub;
use chrono::{DateTime, TimeZone, Utc};
use std::time::Duration;
use t3z_proto::event::Message;
use t3z_proto::request::Role;
use t3z_proto::{ErrorKind, Event, ProtoError, Request};

/// How long a request waits for the environment list.
pub const PARK_LIMIT: Duration = Duration::from_secs(5);

/// A request waiting for the environment list.
#[derive(Debug)]
pub(crate) struct Parked {
    pub reply: Reply,
    pub req: Request,
    pub due: DateTime<Utc>,
}

/// Whether a request needs to know which machine a key or env is on.
pub(crate) fn needs_envs(req: &Request) -> bool {
    !matches!(
        req,
        Request::Hello(_)
            | Request::ListSub(_)
            | Request::ListUnsub(_)
            | Request::ThreadClose(_)
            | Request::Verbose(_)
            | Request::Viewing(_)
            | Request::TermOpen(_)
            | Request::Login(_)
            | Request::Status(_)
            | Request::Shutdown(_)
    )
}

fn not_yet() -> ProtoError {
    ProtoError::new(ErrorKind::Transport, "the environments aren't known yet (is T3 running?)")
}

impl<Tz: TimeZone> Hub<Tz> {
    /// Park a request that needs the environments, or answer it if it can't wait.
    pub(crate) fn park(&mut self, reply: Reply, req: Request) {
        if let Some(e) = &self.envs_error {
            let e = e.to_proto();
            return self.reply_err(&reply, e);
        }
        let due = self.started + crate::dur(PARK_LIMIT);
        if self.now >= due {
            return self.reply_err(&reply, not_yet());
        }
        self.parked.push(Parked { reply, req, due });
    }

    /// The list arrived: run what waited.
    pub(crate) fn unpark(&mut self) {
        for p in std::mem::take(&mut self.parked) {
            if self.clients.contains_key(&p.reply.client) {
                self.request(p.reply, p.req);
            }
        }
    }

    /// Answer parked requests past their limit.
    pub(crate) fn expire_parked(&mut self) {
        let now = self.now;
        let (due, keep): (Vec<Parked>, Vec<Parked>) = std::mem::take(&mut self.parked).into_iter().partition(|p| p.due <= now);
        self.parked = keep;
        for p in due {
            self.reply_err(&p.reply, not_yet());
        }
    }

    /// When the next parked request runs out of time.
    pub(crate) fn parked_deadline(&self) -> Option<DateTime<Utc>> {
        self.parked.iter().map(|p| p.due).min()
    }

    /// The daemon couldn't read the environment list.
    pub(crate) fn envs_failed(&mut self, error: ErrorInfo) {
        let changed = self.envs_error.as_ref().is_none_or(|e| e.kind != error.kind || e.message != error.message);
        self.envs_error = Some(error.clone());
        for p in std::mem::take(&mut self.parked) {
            self.reply_err(&p.reply, error.to_proto());
        }
        if changed {
            let to: Vec<_> = self.clients.iter().filter(|(_, c)| wants_alerts(c.role())).map(|(id, _)| *id).collect();
            for c in to {
                self.envs_alert(c);
            }
        }
    }

    /// Tell one client why the environments can't be read (if they can't).
    pub(crate) fn envs_alert(&mut self, client: crate::ClientId) {
        let Some(e) = self.envs_error.clone() else { return };
        let code = if e.kind == ErrorKind::NeedLogin { ErrorKind::NeedLogin } else { ErrorKind::Transport };
        let ev = Event::Error(Message { key: None, seq: None, msg: e.message, code: Some(code), tool: None });
        self.send_frame(client, ev.to_frame(), true);
    }

    /// T3 refuses (or lacks) t3z's token.
    pub(crate) fn signed_in(&self) -> bool {
        self.envs_error.as_ref().is_none_or(|e| e.kind != ErrorKind::NeedLogin)
    }
}

/// The clients that hear about sign-in and connection trouble.
pub(crate) fn wants_alerts(role: Option<Role>) -> bool {
    matches!(role, Some(Role::Main | Role::Inbox | Role::Cli))
}

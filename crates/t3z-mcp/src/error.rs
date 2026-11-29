//! [`T3Error`]: what a T3 call can fail with, and how that maps to the protocol's errors.
use t3z_proto::{ErrorKind, ProtoError};

/// What T3 says when a linked server is older than this one and can't decode a request or a
/// row ("… did not match this version …").
pub const VERSION_MISMATCH_TEXT: &str = "did not match this version";

/// What T3 says when t3z's sign-in allows less than a thread's mode (the refusal mentions the
/// access "limit").
pub const MODE_DENIED_TEXT: &str = "limit";

/// A failed T3 call (or a local step around one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum T3Error {
    /// No token, or the token expired or was revoked (HTTP 401).
    NeedLogin(String),
    /// The tool refused: t3z's sign-in allows less than the thread's mode.
    ModeDenied {
        /// The tool.
        tool: String,
        /// T3's text.
        message: String,
    },
    /// An older linked T3 server couldn't decode the request or a row.
    VersionMismatch {
        /// The tool.
        tool: String,
        /// T3's text.
        message: String,
    },
    /// The server couldn't be reached, or answered with an HTTP error or garbage.
    Transport(String),
    /// The tool failed.
    Tool {
        /// The tool.
        tool: String,
        /// T3's text, as shown to the user.
        message: String,
    },
    /// A local file isn't there.
    NotFound(String),
    /// Anything else on this side (a file that can't be read, the server isn't running, …).
    Local(String),
}

/// A T3 result.
pub type R<T> = Result<T, T3Error>;

/// `Err(T3Error::Local(m))`.
pub fn err<T>(m: impl Into<String>) -> R<T> {
    Err(T3Error::Local(m.into()))
}

impl T3Error {
    /// A tool's failure, typed by its text: version mismatches and mode refusals are told
    /// apart the way t3z always has, by what T3 says.
    pub fn from_tool(tool: &str, message: impl Into<String>) -> T3Error {
        let (tool, message) = (tool.to_string(), message.into());
        if message.contains(VERSION_MISMATCH_TEXT) {
            T3Error::VersionMismatch { tool, message }
        } else if message.contains(MODE_DENIED_TEXT) {
            T3Error::ModeDenied { tool, message }
        } else {
            T3Error::Tool { tool, message }
        }
    }

    /// The text to show.
    pub fn msg(&self) -> &str {
        match self {
            T3Error::NeedLogin(m) | T3Error::Transport(m) | T3Error::NotFound(m) | T3Error::Local(m) => m,
            T3Error::ModeDenied { message, .. }
            | T3Error::VersionMismatch { message, .. }
            | T3Error::Tool { message, .. } => message,
        }
    }

    /// The tool, for tool failures.
    pub fn tool(&self) -> Option<&str> {
        match self {
            T3Error::ModeDenied { tool, .. } | T3Error::VersionMismatch { tool, .. } | T3Error::Tool { tool, .. } => {
                Some(tool)
            }
            _ => None,
        }
    }

    /// The protocol error kind. A [`T3Error::VersionMismatch`] is the *linked server's* version,
    /// not the client's, so it is a `t3` failure, not `version` (which tells a client to
    /// replace the daemon).
    pub fn kind(&self) -> ErrorKind {
        match self {
            T3Error::NeedLogin(_) => ErrorKind::NeedLogin,
            T3Error::ModeDenied { .. } => ErrorKind::ModeDenied,
            T3Error::VersionMismatch { .. } | T3Error::Tool { .. } => ErrorKind::T3,
            T3Error::Transport(_) => ErrorKind::Transport,
            T3Error::NotFound(_) => ErrorKind::NotFound,
            T3Error::Local(_) => ErrorKind::BadRequest,
        }
    }

    /// As a protocol error.
    pub fn to_proto(&self) -> ProtoError {
        let mut e = ProtoError::new(self.kind(), self.msg());
        e.tool = self.tool().map(String::from);
        e
    }
}

impl std::fmt::Display for T3Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.msg())
    }
}

impl std::error::Error for T3Error {}

impl From<T3Error> for ProtoError {
    fn from(e: T3Error) -> ProtoError {
        e.to_proto()
    }
}

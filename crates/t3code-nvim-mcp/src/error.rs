//! [`T3Error`]: what a T3 call can fail with, and how that maps to the protocol's errors.
use t3code_nvim_proto::{ErrorKind, ProtoError};

/// What T3 says when a linked server is older than this one and can't decode a request or a
/// row ("… did not match this version …").
pub const VERSION_MISMATCH_TEXT: &str = "did not match this version";

/// The tools whose refusals can mean "t3code-nvim's sign-in allows less than this thread's mode":
/// the ones that make a thread run a turn. Only their errors are checked for
/// [`MODE_DENIED_TEXTS`].
pub const MODE_GATED_TOOLS: [&str; 3] = ["t3_thread_send", "t3_thread_send_attachments", "t3_thread_launch"];

/// T3 0.1.13's wording for a mode refusal (from its server bundle):
/// - `OrchestratorThreadAboveModeLimitError`: "Thread … now runs in <mode> mode, above what this
///   caller may change."
/// - `OrchestratorMcpFailure{code: "capability_denied"}`: "… This caller is limited to <mode>."
/// - `OrchestratorRuntimeModeAboveCeilingError`: "<org> limits threads to <mode>. …"
pub const MODE_DENIED_TEXTS: [&str; 4] =
    ["above what this caller may change", "This caller is limited to", "limits threads to", "AboveModeLimit"];

/// The MCP failure code T3 uses for a refused capability.
pub const CAPABILITY_DENIED: &str = "capability_denied";

/// The MCP failure code T3 0.1.13 uses for a thread that doesn't exist (or was deleted):
/// its server bundle answers `failure("thread_not_found", "Thread '<id>' was not found.")`.
pub const THREAD_NOT_FOUND: &str = "thread_not_found";

/// Whether a failure's text is T3's wording for a missing thread (`Thread '<id>' was not
/// found.`, or `Thread <id> is no longer available.` …), for answers that come without the code.
pub fn is_thread_not_found_text(message: &str) -> bool {
    let m = message.trim();
    m.starts_with("Thread ") && (m.ends_with("' was not found.") || m.contains(" is no longer available."))
}

/// A failed T3 call (or a local step around one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum T3Error {
    /// No token, or the token expired or was revoked (HTTP 401).
    NeedLogin(String),
    /// The tool refused: t3code-nvim's sign-in allows less than the thread's mode.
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
    /// Anything else on this side (a file that can't be read, a token that can't be saved, …).
    Local(String),
}

/// A T3 result.
pub type R<T> = Result<T, T3Error>;

/// `Err(T3Error::Local(m))`.
pub fn err<T>(m: impl Into<String>) -> R<T> {
    Err(T3Error::Local(m.into()))
}

impl T3Error {
    /// A tool's failure, typed by its text: version mismatches by T3's wording on any tool;
    /// mode refusals by T3's wording, on the [`MODE_GATED_TOOLS`] only; a missing thread
    /// ([`THREAD_NOT_FOUND`], or its wording) is [`T3Error::NotFound`].
    pub fn from_tool(tool: &str, message: impl Into<String>) -> T3Error {
        T3Error::from_tool_code(tool, None, message)
    }

    /// [`T3Error::from_tool`], with the failure's `code` when T3 sent one: `capability_denied`
    /// is a mode refusal on any tool.
    pub fn from_tool_code(tool: &str, code: Option<&str>, message: impl Into<String>) -> T3Error {
        let (tool, message) = (tool.to_string(), message.into());
        let gated = MODE_GATED_TOOLS.contains(&tool.as_str());
        if message.contains(VERSION_MISMATCH_TEXT) {
            T3Error::VersionMismatch { tool, message }
        } else if code == Some(THREAD_NOT_FOUND) || is_thread_not_found_text(&message) {
            T3Error::NotFound(message)
        } else if code == Some(CAPABILITY_DENIED) || (gated && MODE_DENIED_TEXTS.iter().any(|t| message.contains(t))) {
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

    /// The protocol error kind. Local failures count as `transport` (the call couldn't be
    /// made); `bad_request` is kept for malformed client requests, which never reach here. A [`T3Error::VersionMismatch`] is the *linked server's* version,
    /// not the client's, so it is a `t3` failure, not `version` (which tells a client to
    /// replace the daemon).
    pub fn kind(&self) -> ErrorKind {
        match self {
            T3Error::NeedLogin(_) => ErrorKind::NeedLogin,
            T3Error::ModeDenied { .. } => ErrorKind::ModeDenied,
            T3Error::VersionMismatch { .. } | T3Error::Tool { .. } => ErrorKind::T3,
            T3Error::Transport(_) | T3Error::Local(_) => ErrorKind::Transport,
            T3Error::NotFound(_) => ErrorKind::NotFound,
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

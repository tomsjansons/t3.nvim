//! t3code-nvim terminals (plan §6, rev 3 I2): a terminal always belongs to a thread, runs on that
//! thread's machine in its worktree, and is shown in a Zellij session of its own.
//!
//! Two seams:
//!
//! - [`TerminalBackend`]: *where the shell runs*. [`Open::Exec`] is a command to `exec` in the
//!   pane (v1: [`SshBackend`], [`LocalBackend`]); [`Open::Stream`] is reserved for a backend
//!   that relays bytes itself (the T3 WebSocket RPC; TODO(09: the t3rpc spike decides)).
//!   Which backends a machine uses is its [`TermRoutes`] entry in `t3code-nvim.toml` (`[term]`),
//!   tried in order: the first available one opens.
//! - [`TermHost`]: *where it is shown*. [`ZellijSessionHost`] gives each thread a session
//!   `t3@<machine>-<tag>` ([`session_name`]) whose config is your Zellij config with
//!   `default_shell` replaced by a wrapper script (`~/.cache/t3code-nvim/shell/<session>.sh`) that
//!   runs `t3code-nvim term --key <key> …`. Since Zellij runs `default_shell` for the first pane, every
//!   `new-pane` and every `new-tab` (fact 10), each of them is a fresh terminal for that thread.
//!
//! The pure pieces ([`name`], [`route`], [`kdl`], [`script`], [`prune`], the backends' argv)
//! do no IO and are unit-tested; the IO is in [`host`] (files and the `zellij` CLI, behind
//! [`ZellijCli`] so tests use a fake) and in the backends' availability checks.
//!
//! Lifecycle: the daemon's lifecycle sink kills a thread's session when the policy says
//! `Kill`/`Close` for [`t3code_nvim_lifecycle::Resource::TermSession`] (by default: a settle t3code-nvim made);
//! `t3code-nvim term-session --prune` applies the same policy to leftover sessions ([`prune`]).
pub mod backend;
pub mod config;
pub mod host;
pub mod kdl;
pub mod name;
pub mod prune;
pub mod route;
pub mod script;
mod target;

pub use backend::{
    pick, Backends, CommandSpec, LocalBackend, Open, SshBackend, TermError, TermSession, TerminalBackend,
};
pub use config::{TermConfig, DEFAULT_PREFIX};
pub use host::{OpenMode, Opened, RealZellij, SessionInfo, SessionMeta, TermHost, ZellijCli, ZellijSessionHost};
pub use name::{sanitize, session_name, MAX_SESSION_NAME};
pub use route::{TermRoutes, LOCAL, SSH, T3RPC};
pub use target::TermTarget;

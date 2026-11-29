//! t3code-nvim's client for a T3 server's MCP endpoint.
//!
//! Everything that talks to T3 goes through [`T3Api`]: one `call(tool, args, timeout)` that
//! returns the tool's `structuredContent`. [`T3`] implements it over MCP streamable HTTP
//! (JSON or SSE answers, session ids, retries); tests and the daemon's hub use fakes.
//! [`T3ApiExt`] adds the reads every caller shares (environments, projects, threads with the
//! older-server fallback), and [`login`] runs T3's OAuth sign-in.
//!
//! With the `fake` feature, [`fake`] provides an in-process fake MCP HTTP server.
pub mod client;
pub mod error;
pub mod listing;
pub mod login;
pub mod paths;

#[cfg(any(test, feature = "fake"))]
pub mod fake;

#[cfg(test)]
mod tests;

use serde_json::Value;
use std::time::Duration;
use t3code_nvim_model::Obj;

pub use client::T3;
pub use error::{err, T3Error, R};
pub use listing::{T3ApiExt, ThreadList, LEGACY_PER_PROJECT};
pub use login::{login, login_flow};
pub use paths::{save_token, server_origin};
pub use t3code_nvim_model::Env;

/// The timeout [`T3ApiExt::tool`] uses.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// Something that runs T3 tools: the real server over MCP, or a fake.
pub trait T3Api: Send + Sync {
    /// Run `tool` with `args` (null members are dropped), waiting up to `timeout`. Returns the
    /// tool's `structuredContent` (empty when it has none).
    fn call(&self, tool: &str, args: Value, timeout: Duration) -> Result<Obj, T3Error>;
}

impl<T: T3Api + ?Sized> T3Api for &T {
    fn call(&self, tool: &str, args: Value, timeout: Duration) -> Result<Obj, T3Error> {
        (**self).call(tool, args, timeout)
    }
}

impl<T: T3Api + ?Sized> T3Api for std::sync::Arc<T> {
    fn call(&self, tool: &str, args: Value, timeout: Duration) -> Result<Obj, T3Error> {
        (**self).call(tool, args, timeout)
    }
}

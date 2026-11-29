//! The T3 server: the MCP client and sign-in live in t3code-nvim-mcp, thread states in t3code-nvim-model.
//! Re-exported so the rest of the binary reads as before.
use chrono::Utc;

pub use t3code_nvim_mcp::{err, login, Env, T3ApiExt, T3Error, R, T3};

// ── thread states: see t3code-nvim-model ───────────────────────────────────────────
pub use t3code_nvim_model::state::{norm, set_state, set_tail, tail_state};

/// Older server, finished turn, not settled, touched in the last week.
pub fn needs_tail(t: &t3code_nvim_model::Obj) -> bool {
    t3code_nvim_model::state::needs_tail(t, Utc::now())
}

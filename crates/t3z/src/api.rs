//! The T3 server: the MCP client and sign-in live in t3z-mcp, thread states in t3z-model.
//! Re-exported so the rest of the binary reads as before.
use chrono::Utc;

pub use t3z_mcp::{err, login, Env, T3Api, T3ApiExt, T3Error, R, T3};

// ── thread states: see t3z-model ───────────────────────────────────────────
pub use t3z_model::requests::{request_ids, request_questions};
pub use t3z_model::state::{norm, set_state, set_tail, tail_state};

/// Older server, finished turn, not settled, touched in the last week.
pub fn needs_tail(t: &t3z_model::Obj) -> bool {
    t3z_model::state::needs_tail(t, Utc::now())
}

//! t3code-nvim's pure thread model.
//!
//! Everything here is deterministic: no IO, no environment, no clock. Time comes in as a `now`
//! argument and time zones as a generic [`chrono::TimeZone`], so the board, the bridge and (later)
//! the daemon's sans-IO hub all share one tested definition of what a thread's state is, which
//! threads the list shows, and when a snooze preset wakes.
pub mod children;
pub mod json;
pub mod key;
pub mod list;
pub mod requests;
pub mod snooze;
pub mod state;
pub mod text;
pub mod time;

pub use json::{obj, truthy, Get, Obj};
pub use key::{short, ParseKeyError, ThreadKey};
pub use state::{
    needs_pending, needs_tail, norm, set_state, set_tail, state_order, style, tail_state, thread_state, Env, State,
    Style, Tail,
};

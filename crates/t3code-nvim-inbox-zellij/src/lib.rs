//! t3code-nvim's Zellij inbox (plan §4, rev 3 C4/C5): each tracked thread gets a notifier pane in the
//! session's "T3 inbox" tab, so Zellij's attention tracker (`go-to-next-attention`, the
//! session's inbox) lists threads one by one.
//!
//! - [`osc`]: the escapes a notifier pane writes to its terminal (turn marks, notifications).
//!   The hub sends them to the pane's own `t3code-nvim notify-pane` client.
//! - [`name`]: pane titles, `<glyph> [<machine>: ]<title> [<tag>]`.
//! - [`events`]: `zellij events` / `list-panes` / `run` output, parsed.
//! - [`core`]: the pure state machine: pane bookkeeping, jump debounce, seen, the cap, the
//!   bounce, orphans.
//! - [`zellij`]: [`ZellijInbox`], the IO around it: `zellij --session <s> …` commands and
//!   the long-lived `zellij events` child, restarted with backoff.
pub mod core;
pub mod events;
pub mod name;
pub mod osc;
pub mod zellij;

pub use zellij::{ZellijInbox, ZellijOpts};

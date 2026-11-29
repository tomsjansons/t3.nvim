//! Where the hub's inbox and lifecycle effects go.
//!
//! The real Zellij inbox arrives in chunk 07 and terminal sessions in chunk 08; until then
//! [`NullInbox`] logs each effect (the end-to-end tests read those lines).
use t3z_lifecycle::Action;
use t3z_model::ThreadKey;
use t3z_signals::Attention;

/// Carries out the hub's `Inbox*` effects.
// TODO(07): `t3z-inbox`'s `Inbox` trait (with `InboxEvent`s back) replaces this seam.
pub trait InboxSink: Send {
    /// The thread may need attention: prepare its entry.
    fn track(&mut self, key: &ThreadKey, label: &str);
    /// Raise an attention on the thread's entry.
    fn signal(&mut self, key: &ThreadKey, attention: &Attention);
    /// The user is looking at it.
    fn seen(&mut self, key: &ThreadKey);
    /// Remove its entry.
    fn retire(&mut self, key: &ThreadKey);
}

/// Carries out lifecycle decisions for resources the hub doesn't own (terminal sessions).
// TODO(08): the `TermHost` acts on these.
pub trait LifecycleSink: Send {
    /// Apply the decisions for a thread.
    fn apply(&mut self, key: &ThreadKey, actions: &[Action]);
}

/// No inbox: every effect is logged and dropped.
#[derive(Clone, Copy, Debug, Default)]
pub struct NullInbox;

impl InboxSink for NullInbox {
    fn track(&mut self, key: &ThreadKey, label: &str) {
        crate::log!("inbox track {key} {label:?}");
    }

    fn signal(&mut self, key: &ThreadKey, attention: &Attention) {
        crate::log!("inbox signal {key} {attention:?}");
    }

    fn seen(&mut self, key: &ThreadKey) {
        crate::log!("inbox seen {key}");
    }

    fn retire(&mut self, key: &ThreadKey) {
        crate::log!("inbox retire {key}");
    }
}

impl LifecycleSink for NullInbox {
    fn apply(&mut self, key: &ThreadKey, actions: &[Action]) {
        crate::log!("lifecycle {key} {actions:?}");
    }
}

//! What t3code-nvim itself did to threads, so a later row change can be told apart from someone else's.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use t3code_nvim_model::ThreadKey;

/// An action t3code-nvim issued to T3.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Issued {
    /// `t3_thread_organize` with `settle`.
    Settle,
}

/// One journal line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    /// The thread.
    pub key: ThreadKey,
    /// What t3code-nvim did.
    pub action: Issued,
    /// When it sent it.
    pub at: DateTime<Utc>,
}

/// The actions t3code-nvim issued, newest last. Persisted by the daemon with its baseline.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionJournal {
    /// The entries, in the order they were recorded.
    pub entries: Vec<JournalEntry>,
}

impl ActionJournal {
    /// An empty journal.
    pub fn new() -> ActionJournal {
        ActionJournal::default()
    }

    /// Record that t3code-nvim sent `action` for `key` at `at`.
    pub fn record(&mut self, key: ThreadKey, action: Issued, at: DateTime<Utc>) {
        self.entries.push(JournalEntry { key, action, at });
    }

    /// Record a settle t3code-nvim sent.
    pub fn settled(&mut self, key: ThreadKey, at: DateTime<Utc>) {
        self.record(key, Issued::Settle, at);
    }

    /// Whether t3code-nvim sent `action` for `key` within `window` of `around` (either side: the
    /// server's clock may differ from ours).
    pub fn issued_near(
        &self,
        key: &ThreadKey,
        action: Issued,
        around: DateTime<Utc>,
        window: chrono::Duration,
    ) -> bool {
        self.entries.iter().any(|e| &e.key == key && e.action == action && (e.at - around).abs() <= window)
    }

    /// Forget entries older than `before`.
    pub fn prune(&mut self, before: DateTime<Utc>) {
        self.entries.retain(|e| e.at >= before);
    }
}

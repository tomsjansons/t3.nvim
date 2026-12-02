//! Settle-cause inference.
//!
//! What a thread row says about its PRs (T3 0.1.13, `t3_thread_list`): `pullRequests` lists up
//! to 5 **open** linked PRs (`{host, repository, number, url, source, state, watching,
//! watchStartedAt}`, `state` one of `open|closed|merged|null`); merged and closed ones are left
//! out. `pullRequestCount` counts every visible linked PR, `openPullRequestCount` the open ones.
//! There is no `mergedAt` in the row. So the local evidence of a merge is: a PR that was open
//! in the previous row is missing from the new one while `pullRequestCount` did not drop (it was
//! not unlinked), or an explicit `state: "merged"` (from the row, or from
//! `list_thread_pull_requests` fed in through [`SettleCtx::evidence`]).
use crate::journal::{ActionJournal, Issued};
use crate::SettleCause;
use chrono::{DateTime, Utc};
use serde_json::Value;
use t3code_nvim_model::{Get, Obj, ThreadKey};

/// How close to `settledAt` a settle t3code-nvim sent must be to count as [`SettleCause::ByUs`].
pub const BY_US_WINDOW: chrono::Duration = chrono::Duration::minutes(2);
/// How close to `settledAt` a merge must be seen to count as [`SettleCause::AutoMerge`].
pub const AUTO_MERGE_WINDOW: chrono::Duration = chrono::Duration::minutes(10);

/// A PR's state, as far as the evidence goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PrState {
    /// Open.
    Open,
    /// Merged.
    Merged,
    /// Closed without merging.
    Closed,
    /// It left the row's open list without being unlinked: merged or closed.
    MergedOrClosed,
}

impl PrState {
    fn parse(s: &str) -> Option<PrState> {
        match s {
            "open" | "OPEN" => Some(PrState::Open),
            "merged" | "MERGED" => Some(PrState::Merged),
            "closed" | "CLOSED" => Some(PrState::Closed),
            _ => None,
        }
    }
}

/// One observation of a linked PR.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrEvidence {
    /// The thread it is linked to.
    pub key: ThreadKey,
    /// `owner/name`.
    pub repository: String,
    /// The PR number.
    pub number: i64,
    /// What it was seen as.
    pub state: PrState,
    /// When.
    pub observed_at: DateTime<Utc>,
}

/// A settle to classify.
#[derive(Clone, Copy, Debug)]
pub struct SettleFact<'a> {
    /// The thread.
    pub key: &'a ThreadKey,
    /// The row before the settle.
    pub prev: &'a Obj,
    /// The settled row.
    pub new: &'a Obj,
    /// T3's `settledAt`.
    pub settled_at: Option<DateTime<Utc>>,
    /// When t3code-nvim saw the change.
    pub observed_at: DateTime<Utc>,
}

/// What a classifier may consult besides the rows.
#[derive(Clone, Copy, Debug)]
pub struct SettleCtx<'a> {
    /// What t3code-nvim itself did.
    pub journal: &'a ActionJournal,
    /// PR observations gathered earlier (e.g. from `list_thread_pull_requests`).
    pub evidence: &'a [PrEvidence],
}

/// Decides a settle's [`SettleCause`].
pub trait SettleClassifier {
    /// The cause of this settle.
    fn classify(&self, fact: &SettleFact, ctx: &SettleCtx) -> SettleCause;
}

/// The v1 classifier: journal first, then local merge evidence, else [`SettleCause::Other`].
#[derive(Clone, Copy, Debug)]
pub struct DefaultClassifier {
    /// See [`BY_US_WINDOW`].
    pub by_us_window: chrono::Duration,
    /// See [`AUTO_MERGE_WINDOW`].
    pub merge_window: chrono::Duration,
}

impl Default for DefaultClassifier {
    fn default() -> Self {
        DefaultClassifier { by_us_window: BY_US_WINDOW, merge_window: AUTO_MERGE_WINDOW }
    }
}

impl SettleClassifier for DefaultClassifier {
    fn classify(&self, fact: &SettleFact, ctx: &SettleCtx) -> SettleCause {
        let at = fact.settled_at.unwrap_or(fact.observed_at);
        if ctx.journal.issued_near(fact.key, Issued::Settle, at, self.by_us_window) {
            return SettleCause::ByUs;
        }
        let here = pr_evidence(fact.key, Some(fact.prev), fact.new, fact.observed_at);
        let merged = here.iter().chain(ctx.evidence).any(|e| {
            &e.key == fact.key
                && matches!(e.state, PrState::Merged | PrState::MergedOrClosed)
                && (e.observed_at - at).abs() <= self.merge_window
        });
        if merged {
            SettleCause::AutoMerge
        } else {
            SettleCause::Other
        }
    }
}

fn prs(row: &Obj) -> Vec<(String, i64, Option<PrState>)> {
    row.arr("pullRequests")
        .iter()
        .map(|p: &Value| (p.st("repository").to_string(), p.i("number"), PrState::parse(p.st("state"))))
        .collect()
}

/// PR observations from one row change: explicit states in the new row, plus PRs that left the
/// open list while the link count held (merged or closed).
pub fn pr_evidence(key: &ThreadKey, prev: Option<&Obj>, new: &Obj, now: DateTime<Utc>) -> Vec<PrEvidence> {
    let ev = |repository: &str, number: i64, state| PrEvidence {
        key: key.clone(),
        repository: repository.into(),
        number,
        state,
        observed_at: now,
    };
    let now_prs = prs(new);
    let mut out: Vec<PrEvidence> = now_prs.iter().filter_map(|(r, n, s)| Some(ev(r, *n, (*s)?))).collect();
    let Some(prev) = prev else { return out };
    let unlinked = new.contains_key("pullRequestCount") && new.i("pullRequestCount") < prev.i("pullRequestCount");
    // T3 lists at most 5 open PRs; only trust a disappearance when the open count dropped too
    let open_dropped =
        !new.contains_key("openPullRequestCount") || new.i("openPullRequestCount") < prev.i("openPullRequestCount");
    if unlinked || !open_dropped {
        return out;
    }
    for (r, n, s) in prs(prev) {
        let open = matches!(s, None | Some(PrState::Open));
        if open && !now_prs.iter().any(|(r2, n2, _)| r2 == &r && *n2 == n) {
            out.push(ev(&r, n, PrState::MergedOrClosed));
        }
    }
    out
}

//! What lifecycle events mean for a thread's resources.
use crate::{LifecycleEvent, SettleCause};
use serde::{Deserialize, Serialize};
use t3code_nvim_model::ThreadKey;

/// Something t3code-nvim keeps per thread.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resource {
    /// Its terminal session (`t3@<machine>-<tag>`).
    TermSession,
    /// Its notifier pane in the inbox.
    NotifierPane,
    /// The daemon's follower of its transcript.
    Follower,
}

/// What to do with a resource. Ordered by strength: `Keep < Close < Kill`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verb {
    /// Leave it as it is (stated, so a decision is visible).
    Keep,
    /// Retire it gracefully.
    Close,
    /// Tear it down, processes and all.
    Kill,
}

/// One decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Action {
    /// What it applies to.
    pub resource: Resource,
    /// What to do.
    pub verb: Verb,
}

/// The thread a policy decides for, and the resources it currently has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadView {
    /// The thread.
    pub key: ThreadKey,
    /// Its live resources.
    pub resources: Vec<Resource>,
}

impl ThreadView {
    /// Whether the thread has this resource.
    pub fn has(&self, r: Resource) -> bool {
        self.resources.contains(&r)
    }
}

/// Maps an event to actions. Only resources the thread has may appear, each at most once.
///
/// One row change can yield several events (say `TurnEnded` and `Settled`). The hub asks the
/// policy for each and combines the answers with [`merge_actions`]: per resource the strongest
/// verb wins (`Kill > Close > Keep`), so no event can undo a stronger decision of another.
pub trait LifecyclePolicy {
    /// The actions for this event.
    fn on(&self, ev: &LifecycleEvent, thread: &ThreadView) -> Vec<Action>;
}

/// The v1 policy (rev 3, I3), with its terminal-session verbs tunable from `t3code-nvim.toml`:
///
/// ```toml
/// [lifecycle]
/// on_manual_settle = "kill"   # settled from t3code-nvim (`s` in the list, :T3Settle)
/// on_auto_settle = "keep"     # settled by T3 when a linked PR merged
/// on_other_settle = "keep"    # settled anywhere else (the phone, the web app, an idle rule)
/// ```
///
/// - settled: the terminal session gets the verb for the settle's cause (defaults above), the
///   notifier pane is retired;
/// - archived or gone: kill both.
///
/// Everything else leaves the resources alone. (`"close"` is accepted too and means the same
/// as `"kill"` for a terminal session.)
///
/// To change more than these three verbs, edit [`DefaultPolicy::on`] or wrap/replace the
/// policy (see the crate docs); the daemon builds it in `t3code_nvim_daemon::term::lifecycle_policy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DefaultPolicy {
    /// A settle t3code-nvim sent ([`SettleCause::ByUs`]): what happens to the terminal session.
    pub on_manual_settle: Verb,
    /// A settle on a linked PR's merge ([`SettleCause::AutoMerge`]).
    pub on_auto_settle: Verb,
    /// Any other settle ([`SettleCause::Other`], and causes added later).
    pub on_other_settle: Verb,
}

impl Default for DefaultPolicy {
    fn default() -> Self {
        DefaultPolicy { on_manual_settle: Verb::Kill, on_auto_settle: Verb::Keep, on_other_settle: Verb::Keep }
    }
}

impl DefaultPolicy {
    /// The terminal session's verb for a settle of this cause.
    pub fn settle_verb(&self, cause: SettleCause) -> Verb {
        match cause {
            SettleCause::ByUs => self.on_manual_settle,
            SettleCause::AutoMerge => self.on_auto_settle,
            _ => self.on_other_settle,
        }
    }
}

impl LifecyclePolicy for DefaultPolicy {
    fn on(&self, ev: &LifecycleEvent, thread: &ThreadView) -> Vec<Action> {
        use Resource::*;
        use Verb::*;
        let want: Vec<(Resource, Verb)> = match ev {
            LifecycleEvent::Settled { cause, .. } => {
                vec![(TermSession, self.settle_verb(*cause)), (NotifierPane, Close)]
            }
            LifecycleEvent::Archived | LifecycleEvent::Gone => vec![(TermSession, Kill), (NotifierPane, Kill)],
            _ => vec![],
        };
        want.into_iter().filter(|(r, _)| thread.has(*r)).map(|(resource, verb)| Action { resource, verb }).collect()
    }
}

/// Combine the actions for several events: one action per resource, the strongest verb winning
/// (`Kill > Close > Keep`). Resources come out in [`Resource`] order.
pub fn merge_actions(actions: impl IntoIterator<Item = Action>) -> Vec<Action> {
    let mut best = std::collections::BTreeMap::<Resource, Verb>::new();
    for a in actions {
        let v = best.entry(a.resource).or_insert(a.verb);
        *v = (*v).max(a.verb);
    }
    best.into_iter().map(|(resource, verb)| Action { resource, verb }).collect()
}

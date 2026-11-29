//! What lifecycle events mean for a thread's resources.
use crate::{LifecycleEvent, SettleCause};
use serde::{Deserialize, Serialize};
use t3z_model::ThreadKey;

/// Something t3z keeps per thread.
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

/// What to do with a resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
pub trait LifecyclePolicy {
    /// The actions for this event.
    fn on(&self, ev: &LifecycleEvent, thread: &ThreadView) -> Vec<Action>;
}

/// The v1 policy (rev 3, I3):
/// - settled by us: kill the terminal session, retire the notifier pane;
/// - settled otherwise (auto-merge, elsewhere, unknown): keep the session, retire the notifier;
/// - archived or gone: kill both.
///
/// Everything else leaves the resources alone.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultPolicy;

impl LifecyclePolicy for DefaultPolicy {
    fn on(&self, ev: &LifecycleEvent, thread: &ThreadView) -> Vec<Action> {
        use Resource::*;
        use Verb::*;
        let want: &[(Resource, Verb)] = match ev {
            LifecycleEvent::Settled { cause: SettleCause::ByUs, .. } => &[(TermSession, Kill), (NotifierPane, Close)],
            LifecycleEvent::Settled { .. } => &[(TermSession, Keep), (NotifierPane, Close)],
            LifecycleEvent::Archived | LifecycleEvent::Gone => &[(TermSession, Kill), (NotifierPane, Kill)],
            _ => &[],
        };
        want.iter().filter(|(r, _)| thread.has(*r)).map(|&(resource, verb)| Action { resource, verb }).collect()
    }
}

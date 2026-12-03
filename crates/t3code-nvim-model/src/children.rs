//! Child threads working for a parent. T3 ends a parent's turn as soon as it has started its
//! children (subagents, `delegate_task` runs), so the parent reads as done while they still
//! work. The list hides the children, so their work shows on the parent instead: a parent that
//! is done or idle while a child is busy is waiting.
use crate::json::{Get, Obj};
use crate::state::State;
use std::collections::HashSet;

/// A thread, as `(environment id, thread id)`.
pub type ThreadRef = (String, String);

/// The thread a normalized row works for: the thread a delegated one was started from
/// (`delegatedFrom`, perhaps on another machine), or a subagent's parent on its own machine
/// (`parentThreadId`). `None` for top-level threads and forks.
pub fn parent_of(t: &Obj) -> Option<ThreadRef> {
    if let Some(d) = t.get("delegatedFrom") {
        if let (Some(env), Some(tid)) = (d.s("environmentId"), d.s("threadId")) {
            return Some((env.to_string(), tid.to_string()));
        }
    }
    if t.st("relationshipToParent") == "subagent" {
        if let (Some(env), Some(tid)) = (t.s("env"), t.s("parentThreadId")) {
            return Some((env.to_string(), tid.to_string()));
        }
    }
    None
}

/// A child in this state is still working for its parent.
fn busy(s: State) -> bool {
    matches!(s, State::Running | State::Waiting | State::NeedsYou)
}

/// The parents of the busy children among normalized rows (their `state` set).
pub fn busy_parents<'a>(rows: impl IntoIterator<Item = &'a Obj>) -> HashSet<ThreadRef> {
    rows.into_iter().filter(|t| State::parse(t.st("state")).is_some_and(busy)).filter_map(parent_of).collect()
}

/// A parent's state given whether a child of it is busy: done or idle becomes waiting. Other
/// states stay (a question, a failure or a limit on the parent itself comes first; settled was
/// the user's choice).
pub fn roll_up(own: State, child_busy: bool) -> State {
    match own {
        State::Done | State::Idle if child_busy => State::Waiting,
        s => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::obj;
    use serde_json::json;

    fn r(v: serde_json::Value) -> Obj {
        obj(v)
    }

    #[test]
    fn parents() {
        let sub = r(json!({"env": "L", "relationshipToParent": "subagent", "parentThreadId": "p"}));
        assert_eq!(parent_of(&sub), Some(("L".into(), "p".into())));
        let fork = r(json!({"env": "L", "relationshipToParent": "fork", "parentThreadId": "p"}));
        assert_eq!(parent_of(&fork), None);
        let del = r(json!({"env": "R", "delegatedFrom": {"environmentId": "L", "threadId": "p", "title": "x"}}));
        assert_eq!(parent_of(&del), Some(("L".into(), "p".into())));
        assert_eq!(parent_of(&r(json!({"env": "L", "parentThreadId": null, "relationshipToParent": null}))), None);
    }

    #[test]
    fn busy_children_only() {
        let child = |tid: &str, parent: &str, state: &str| {
            r(
                json!({"env": "L", "threadId": tid, "relationshipToParent": "subagent", "parentThreadId": parent, "state": state}),
            )
        };
        let rows = [
            child("a", "p1", "running"),
            child("b", "p2", "done"),
            child("c", "p3", "waiting"),
            child("d", "p4", "needs_you"),
            child("e", "p5", "failed"),
            r(json!({"env": "L", "threadId": "p6", "state": "running"})),
        ];
        let got = busy_parents(&rows);
        let want: HashSet<ThreadRef> = ["p1", "p3", "p4"].iter().map(|p| ("L".to_string(), p.to_string())).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn rolls_up_only_finished_parents() {
        for s in State::ALL {
            assert_eq!(roll_up(s, false), s);
        }
        assert_eq!(roll_up(State::Done, true), State::Waiting);
        assert_eq!(roll_up(State::Idle, true), State::Waiting);
        for s in [State::NeedsYou, State::Limited, State::Failed, State::Running, State::Waiting, State::Settled] {
            assert_eq!(roll_up(s, true), s);
        }
    }
}

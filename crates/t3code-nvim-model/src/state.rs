//! A thread's state, derived from the row T3 returns (plus, for older servers, its last items).
use crate::json::{Get, Obj};
use crate::key::short;
use crate::time::parse_iso;
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::OnceLock;

/// T3 statuses that mean a turn is in progress.
pub const ACTIVE: &[&str] = &["preparing", "queued", "starting", "running"];

/// A machine t3code-nvim reads threads from: this one or a linked one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Env {
    /// T3's environment id.
    pub id: String,
    /// What to call it (the hostname for this machine, T3's link label otherwise).
    pub label: String,
    /// This machine's own server.
    pub local: bool,
}

/// What a thread is doing, as far as the user cares. Declared in board order. Serializes as
/// its [`State::as_str`] name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// It asked a question or needs an approval.
    NeedsYou,
    /// Its latest turn hit a usage limit.
    Limited,
    /// Its latest turn failed.
    Failed,
    /// Its latest turn finished.
    Done,
    /// A turn is in progress.
    Running,
    /// The turn ended, but it waits on background tasks or another thread.
    Waiting,
    /// Nothing has happened yet.
    Idle,
    /// Settled or archived.
    Settled,
}

impl State {
    /// Every state, in board order.
    pub const ALL: [State; 8] = [
        State::NeedsYou,
        State::Limited,
        State::Failed,
        State::Done,
        State::Running,
        State::Waiting,
        State::Idle,
        State::Settled,
    ];

    /// The name t3code-nvim uses in rows, events and the Neovim plugin (`needs_you`, `running`, ...).
    pub fn as_str(self) -> &'static str {
        match self {
            State::NeedsYou => "needs_you",
            State::Limited => "limited",
            State::Failed => "failed",
            State::Done => "done",
            State::Running => "running",
            State::Waiting => "waiting",
            State::Idle => "idle",
            State::Settled => "settled",
        }
    }

    /// The state with that name, if any.
    pub fn parse(s: &str) -> Option<State> {
        State::ALL.into_iter().find(|st| st.as_str() == s)
    }

    /// Glyph, colour and group label.
    pub fn style(self) -> Style {
        let (glyph, col, label) = match self {
            State::NeedsYou => ("◆", "38;5;208", "needs you"),
            State::Limited => ("!", "38;5;214", "limited"),
            State::Failed => ("✗", "38;5;160", "failed"),
            State::Done => ("✓", "38;5;35", "done"),
            State::Running => ("●", "38;5;33", "working"),
            State::Waiting => ("◌", "38;5;33", "working"), // waits on background tasks / threads
            State::Idle => ("○", "38;5;245", "idle"),
            State::Settled => ("·", "38;5;240", "settled"),
        };
        Style { glyph, col, label }
    }

    /// Position in the board (lower is higher up).
    pub fn order(self) -> usize {
        self as usize
    }
}

impl std::fmt::Display for State {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a state is drawn. States with the same label share a board group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    /// One-cell glyph.
    pub glyph: &'static str,
    /// ANSI SGR colour code.
    pub col: &'static str,
    /// Group label.
    pub label: &'static str,
}

/// The style of a state by name; unknown names draw as idle.
pub fn style(state: &str) -> Style {
    State::parse(state).unwrap_or(State::Idle).style()
}

/// The board position of a state by name; unknown names sort with idle.
pub fn state_order(state: &str) -> usize {
    State::parse(state).unwrap_or(State::Idle).order()
}

/// A thread row's state. Total: every object, however odd, has one.
pub fn thread_state(t: &Obj) -> State {
    let st = t.st("status");
    if t.i("pendingRequestCount") > 0 {
        return State::NeedsYou;
    }
    if ACTIVE.contains(&st) {
        return State::Running;
    }
    if t.b("settled") || t.b("archived") {
        return State::Settled;
    }
    // newer servers report waits directly (status "waiting": the turn ended, background work is
    // pending); for older ones `_tail` comes from the thread's last items
    if st == "waiting" || t.b("pendingBackgroundTasks") || t.b("blockedOnThreadWait") || t.st("_tail") == "waiting" {
        return State::Waiting;
    }
    if t.st("_tail") == "limited" {
        return State::Limited;
    }
    if st == "failed" {
        return State::Failed;
    }
    if ["completed", "cancelled", "interrupted", "rolled_back"].contains(&st) {
        return State::Done;
    }
    State::Idle
}

/// What an older server's thread tail says ([`tail_state`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tail {
    /// Background tasks or a waited-on thread are still pending.
    Waiting,
    /// The latest turn hit a usage limit.
    Limited,
}

impl Tail {
    /// The value stored in a row's `_tail` field.
    pub fn as_str(self) -> &'static str {
        match self {
            Tail::Waiting => "waiting",
            Tail::Limited => "limited",
        }
    }
}

const WAIT_TOOLS: &[&str] = &["t3_background_wait", "t3_thread_wait"];

/// For servers that don't report waits (0.1.6), from a thread's last items:
/// "limited" if its latest turn hit a usage limit; "waiting" if background tasks or another
/// thread it waits on are still pending. That can outlast the turn that started them: a Monitor
/// wakes the thread, the turn ends, and T3 keeps it Waiting until the task stops.
pub fn tail_state(items: &[Value], run_id: Option<&str>) -> Option<Tail> {
    static RE: OnceLock<(Regex, Regex, Regex)> = OnceLock::new();
    let (re_false, re_matched, re_stop) = RE.get_or_init(|| {
        (
            Regex::new(r#"\\?"waiting\\?"\s*:\s*false"#).unwrap(),
            Regex::new(r#"\\?"matched\\?"\s*:\s*\[([^\]]*)\]"#).unwrap(),
            Regex::new(r"(?i)stopped|completed|finished|exited|failed|killed|cancel").unwrap(),
        )
    });
    let text_of = |it: &Value| format!("{} {}", it.st("title"), it.st("text"));
    let latest: Vec<&Value> = match run_id {
        Some(r) => items.iter().filter(|i| i.s("runId") == Some(r)).collect(),
        None => items.iter().collect(),
    };
    for it in latest.iter().rev() {
        if it.st("type") == "error" && text_of(it).to_lowercase().contains("limit") {
            return Some(Tail::Limited);
        }
    }
    let mut waiting = false;
    for it in items {
        let (typ, text) = (it.st("type"), text_of(it));
        if (typ == "dynamic_tool" || typ == "mcp_tool_call") && WAIT_TOOLS.iter().any(|w| text.contains(w)) {
            if re_false.is_match(&text) {
                waiting = false;
            } else if text.contains("t3_thread_wait") {
                waiting = true;
            } else {
                waiting = match re_matched.captures(&text) {
                    Some(m) => !m[1].trim().is_empty(),
                    None => true,
                };
            }
        } else if typ == "notification" && re_stop.is_match(&text) {
            waiting = false;
        }
    }
    waiting.then_some(Tail::Waiting)
}

/// Older server, finished turn, not settled, touched in the week before `now`: its state needs
/// [`tail_state`] from its last items.
pub fn needs_tail(t: &Obj, now: DateTime<Utc>) -> bool {
    if t.contains_key("pendingBackgroundTasks") || t.b("settled") || ACTIVE.contains(&t.st("status")) {
        return false;
    }
    match parse_iso(t.s("updatedAt")) {
        Some(d) => now - d < chrono::Duration::days(7),
        None => false,
    }
}

/// A row whose turn is still going but that doesn't say whether it has open questions:
/// `t3_thread_list` leaves `pendingRequestCount` out (only `t3_thread_read` has it), so the
/// count comes from a read of the thread.
pub fn needs_pending(t: &Obj) -> bool {
    let st = t.st("status");
    !t.contains_key("pendingRequestCount") && (ACTIVE.contains(&st) || st == "waiting")
}

/// A thread row from T3 with t3code-nvim's fields added: `env`, `env_label`, `env_local`, `state`, `tag`.
pub fn norm(t: &Obj, env: &Env) -> Obj {
    let mut t = t.clone();
    t.insert("env".into(), env.id.clone().into());
    t.insert("env_label".into(), env.label.clone().into());
    t.insert("env_local".into(), env.local.into());
    let state = thread_state(&t);
    t.insert("state".into(), state.as_str().into());
    let tag = short(&env.id, t.st("threadId"));
    t.insert("tag".into(), tag.into());
    t
}

/// Recompute a row's `state` (after its `_tail` or settled/snoozed fields changed).
pub fn set_state(t: &mut Obj) {
    let s = thread_state(t);
    t.insert("state".into(), s.as_str().into());
}

/// Record a row's [`tail_state`] in its `_tail` field (`null` for none).
pub fn set_tail(t: &mut Obj, tail: Option<Tail>) {
    t.insert("_tail".into(), tail.map(|t| Value::from(t.as_str())).unwrap_or(Value::Null));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::obj;
    use proptest::prelude::*;
    use serde_json::json;

    fn t(v: Value) -> State {
        thread_state(&obj(v))
    }

    #[test]
    fn pending_needs_a_read() {
        assert!(needs_pending(&obj(json!({"status": "running"}))));
        assert!(needs_pending(&obj(json!({"status": "waiting"}))));
        assert!(!needs_pending(&obj(json!({"status": "running", "pendingRequestCount": 0}))));
        assert!(!needs_pending(&obj(json!({"status": "completed"}))));
    }

    #[test]
    fn waiting_is_not_needs_you() {
        // 0.1.13: turn ended, a background task is pending
        assert_eq!(
            t(json!({"status": "waiting", "pendingBackgroundTasks": [{}], "blockedOnThreadWait": false})),
            State::Waiting
        );
        assert_eq!(t(json!({"status": "waiting"})), State::Waiting);
        assert_eq!(t(json!({"status": "waiting", "pendingRequestCount": 1})), State::NeedsYou);
        assert_eq!(t(json!({"status": "running", "pendingRequestCount": 2})), State::NeedsYou);
        assert_eq!(t(json!({"status": "waiting", "settled": true})), State::Settled);
        assert_eq!(t(json!({"status": "completed", "blockedOnThreadWait": true})), State::Waiting);
    }

    #[test]
    fn table() {
        assert_eq!(t(json!({})), State::Idle);
        assert_eq!(t(json!({"status": "queued"})), State::Running);
        assert_eq!(t(json!({"status": "failed"})), State::Failed);
        assert_eq!(t(json!({"status": "failed", "_tail": "limited"})), State::Limited);
        assert_eq!(t(json!({"status": "interrupted"})), State::Done);
        assert_eq!(t(json!({"status": "completed", "archived": true})), State::Settled);
        assert_eq!(t(json!({"status": "completed", "_tail": "waiting"})), State::Waiting);
    }

    #[test]
    fn styles_follow_the_old_table() {
        let order: Vec<&str> = State::ALL.iter().map(|s| s.as_str()).collect();
        assert_eq!(order, ["needs_you", "limited", "failed", "done", "running", "waiting", "idle", "settled"]);
        assert_eq!(style("waiting").label, style("running").label);
        assert_eq!(style("bogus"), style("idle"));
        assert_eq!(state_order("bogus"), 6);
        assert_eq!(state_order("settled"), 7);
    }

    #[test]
    fn serde_names_match_as_str() {
        for s in State::ALL {
            assert_eq!(serde_json::to_value(s).unwrap(), Value::from(s.as_str()));
            assert_eq!(serde_json::from_value::<State>(Value::from(s.as_str())).unwrap(), s);
        }
        assert!(serde_json::from_value::<State>(Value::from("NeedsYou")).is_err());
    }

    #[test]
    fn set_tail_writes_the_string() {
        let mut r = obj(json!({"status": "completed"}));
        set_tail(&mut r, Some(Tail::Limited));
        assert_eq!(r.st("_tail"), "limited");
        set_state(&mut r);
        assert_eq!(r.st("state"), "limited");
        set_tail(&mut r, None);
        assert_eq!(r.get("_tail"), Some(&Value::Null));
    }

    #[test]
    fn tails() {
        let wait =
            json!({"type": "mcp_tool_call", "text": "{\"toolName\":\"t3_background_wait\",\"matched\":[\"x\"]}"});
        let wait_done = json!({"type": "mcp_tool_call", "text": "t3_background_wait {\"waiting\": false}"});
        let thread_wait = json!({"type": "dynamic_tool", "title": "t3_thread_wait"});
        let stop = json!({"type": "notification", "text": "task stopped"});
        assert_eq!(tail_state(std::slice::from_ref(&wait), None), Some(Tail::Waiting));
        assert_eq!(tail_state(&[wait.clone(), wait_done], None), None);
        assert_eq!(tail_state(&[wait.clone(), stop], None), None);
        assert_eq!(tail_state(&[thread_wait], None), Some(Tail::Waiting));
        let lim = json!({"type": "error", "text": "Usage LIMIT reached", "runId": "r2"});
        assert_eq!(tail_state(&[wait.clone(), lim.clone()], Some("r2")), Some(Tail::Limited));
        assert_eq!(tail_state(&[wait, lim], Some("r1")), Some(Tail::Waiting));
    }

    #[test]
    fn tails_needed() {
        let now = parse_iso(Some("2026-01-10T00:00:00Z")).unwrap();
        let row = |v: Value| needs_tail(&obj(v), now);
        assert!(row(json!({"status": "completed", "updatedAt": "2026-01-09T00:00:00Z"})));
        assert!(!row(json!({"status": "completed", "updatedAt": "2026-01-01T00:00:00Z"})));
        assert!(!row(json!({"status": "running", "updatedAt": "2026-01-09T00:00:00Z"})));
        assert!(!row(
            json!({"status": "completed", "updatedAt": "2026-01-09T00:00:00Z", "pendingBackgroundTasks": []})
        ));
        assert!(!row(json!({"status": "completed"})));
    }

    #[test]
    fn norm_adds_fields() {
        let env = Env { id: "e1".into(), label: "box".into(), local: false };
        let r = norm(&obj(json!({"threadId": "t1", "status": "completed"})), &env);
        assert_eq!(r.st("state"), "done");
        assert_eq!(r.st("tag"), short("e1", "t1"));
        assert_eq!(r.st("env_label"), "box");
        assert!(!r.b("env_local"));
    }

    fn arb_json() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::from),
            any::<i64>().prop_map(Value::from),
            any::<f64>().prop_filter("finite", |f| f.is_finite()).prop_map(Value::from),
            "[a-z_]{0,12}".prop_map(Value::from),
            any::<i64>().prop_map(|n| Value::from(n.to_string())), // stringified numbers
            Just(Value::from("1")),
            prop_oneof![
                Just("waiting"),
                Just("running"),
                Just("queued"),
                Just("failed"),
                Just("completed"),
                Just("limited"),
                Just("idle"),
                Just("cancelled")
            ]
            .prop_map(Value::from),
        ];
        leaf.prop_recursive(2, 8, 4, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..3).prop_map(Value::from),
                prop::collection::vec(("[a-z]{1,6}", inner), 0..3)
                    .prop_map(|kv| Value::Object(kv.into_iter().collect())),
            ]
        })
    }

    fn arb_row() -> impl Strategy<Value = Obj> {
        let keys = prop_oneof![
            Just("status"),
            Just("pendingRequestCount"),
            Just("settled"),
            Just("archived"),
            Just("pendingBackgroundTasks"),
            Just("blockedOnThreadWait"),
            Just("_tail"),
            Just("updatedAt"),
            Just("other")
        ];
        prop::collection::vec((keys, arb_json()), 0..8)
            .prop_map(|kv| kv.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    proptest! {
        #[test]
        fn total(row in arb_row()) {
            let s = thread_state(&row);
            prop_assert!(State::ALL.contains(&s));
            prop_assert_eq!(State::parse(s.as_str()), Some(s));
        }

        #[test]
        fn pending_requests_need_you(mut row in arb_row(), n in 1i64..1000) {
            row.insert("pendingRequestCount".into(), n.into());
            prop_assert_eq!(thread_state(&row), State::NeedsYou);
        }

        #[test]
        fn waiting_never_needs_you(mut row in arb_row()) {
            row.insert("status".into(), "waiting".into());
            let pending = row.i("pendingRequestCount") > 0;
            let st = thread_state(&row);
            prop_assert_eq!(st == State::NeedsYou, pending);
            if !pending {
                prop_assert!(st == State::Waiting || st == State::Settled, "{:?}", st);
            }
        }
    }
}

//! `zellij events` output (JSON lines) and `list-panes -j`, parsed into [`ZEvent`]s and
//! [`PaneInfo`]s. Pure: text in, values out; anything unknown or malformed is skipped.
use serde_json::Value;

/// A Zellij client (a terminal attached to the session).
pub type ClientId = u64;

/// One pane as `initial_state` or `list-panes -j` describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaneInfo {
    /// Its terminal pane id (`terminal_<id>`).
    pub id: u32,
    /// Its tab's stable id.
    pub tab: u32,
    /// Its title.
    pub title: String,
    /// Its attention status (`NeedsYou`, `Failed`, `Done`, `Idle`, `NewOutput`, …; empty when
    /// not reported, as in `initial_state`).
    pub status: String,
    /// It ignores new output (`None`: not reported).
    pub ignore_output: Option<bool>,
}

/// What `zellij events` reported (the types t3code-nvim asks for).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZEvent {
    /// The session as it is when the stream starts.
    Initial {
        /// Every terminal pane.
        panes: Vec<PaneInfo>,
        /// Every client: its tab and pane.
        clients: Vec<(ClientId, Option<u32>, Option<u32>)>,
    },
    /// A client switched tab.
    TabFocused {
        /// The client.
        client: ClientId,
        /// The tab.
        tab: u32,
    },
    /// A client's focus moved to a pane.
    PaneFocused {
        /// The client.
        client: ClientId,
        /// The terminal pane (`None`: a plugin pane).
        pane: Option<u32>,
        /// Its tab.
        tab: Option<u32>,
    },
    /// A pane closed.
    PaneClosed {
        /// The terminal pane (`None`: a plugin pane).
        pane: Option<u32>,
    },
    /// A client attached.
    ClientAttached {
        /// The client.
        client: ClientId,
    },
    /// A client detached.
    ClientDetached {
        /// The client.
        client: ClientId,
    },
}

/// `terminal_<n>` (or a bare number) as a pane id; plugin panes give `None`.
pub fn terminal_id(v: &Value) -> Option<u32> {
    match v {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(s) => s.strip_prefix("terminal_").unwrap_or(s).parse().ok(),
        _ => None,
    }
}

fn u32_of(v: Option<&Value>) -> Option<u32> {
    v.and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok())
}

fn pane_info(p: &Value) -> Option<PaneInfo> {
    let id = p.get("pane_id").or_else(|| p.get("id"))?;
    if p.get("is_plugin").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    if let Value::String(s) = id {
        if !s.starts_with("terminal_") && s.parse::<u32>().is_err() {
            return None;
        }
    }
    Some(PaneInfo {
        id: terminal_id(id)?,
        tab: u32_of(p.get("tab_id"))?,
        title: p.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
        status: p.pointer("/attention/status").and_then(Value::as_str).unwrap_or("").to_string(),
        ignore_output: p.pointer("/attention/ignore_output").and_then(Value::as_bool),
    })
}

/// One line of `zellij events` output.
pub fn parse_event(line: &str) -> Option<ZEvent> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    let client = || v.get("client_id").and_then(Value::as_u64);
    Some(match v.get("event")?.as_str()? {
        "initial_state" => ZEvent::Initial {
            panes: v
                .get("panes")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(pane_info).collect())
                .unwrap_or_default(),
            clients: v
                .get("clients")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|c| {
                            let id = c.get("client_id")?.as_u64()?;
                            Some((id, u32_of(c.get("tab_id")), c.get("pane_id").and_then(terminal_id)))
                        })
                        .collect()
                })
                .unwrap_or_default(),
        },
        "tab_focused" => ZEvent::TabFocused { client: client()?, tab: u32_of(v.get("tab_id"))? },
        "pane_focused" => ZEvent::PaneFocused {
            client: client()?,
            pane: v.get("pane_id").and_then(terminal_id),
            tab: u32_of(v.get("tab_id")),
        },
        "pane_closed" => ZEvent::PaneClosed { pane: v.get("pane_id").and_then(terminal_id) },
        "client_attached" => ZEvent::ClientAttached { client: client()? },
        "client_detached" => ZEvent::ClientDetached { client: client()? },
        _ => return None,
    })
}

/// `zellij action list-panes -a -j` output: its terminal panes.
pub fn parse_list_panes(text: &str) -> Option<Vec<PaneInfo>> {
    let v: Value = serde_json::from_str(text.trim()).ok()?;
    Some(
        v.as_array()?
            .iter()
            .filter(|p| p.get("exited").and_then(Value::as_bool) != Some(true))
            .filter_map(pane_info)
            .collect(),
    )
}

/// `zellij run` output: the new pane's id (`terminal_<n>`).
pub fn parse_created(text: &str) -> Option<u32> {
    let s = text.trim().lines().last()?.trim();
    s.strip_prefix("terminal_")?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_lines() {
        // as Zellij 0.46.1 prints them
        let init = r#"{"event":"initial_state","session_name":"t3nt-exp1","tabs":[{"tab_id":0,"position":0,"name":"T3"}],"panes":[{"pane_id":"terminal_0","tab_id":0,"title":"main","is_plugin":false},{"pane_id":"plugin_1","tab_id":0,"title":"tab-bar","is_plugin":true}],"clients":[{"client_id":1,"tab_id":0,"pane_id":"terminal_0","mode":"normal"}]}"#;
        assert_eq!(
            parse_event(init),
            Some(ZEvent::Initial {
                panes: vec![PaneInfo { id: 0, tab: 0, title: "main".into(), ..Default::default() }],
                clients: vec![(1, Some(0), Some(0))]
            })
        );
        assert_eq!(
            parse_event(r#"{"event":"tab_focused","client_id":1,"tab_id":1,"previous_tab_id":0}"#),
            Some(ZEvent::TabFocused { client: 1, tab: 1 })
        );
        assert_eq!(
            parse_event(
                r#"{"event":"pane_focused","client_id":1,"pane_id":"terminal_5","tab_id":1,"previous_pane_id":"terminal_0"}"#
            ),
            Some(ZEvent::PaneFocused { client: 1, pane: Some(5), tab: Some(1) })
        );
        assert_eq!(
            parse_event(r#"{"event":"pane_focused","client_id":1,"pane_id":"plugin_2","tab_id":1}"#),
            Some(ZEvent::PaneFocused { client: 1, pane: None, tab: Some(1) })
        );
        assert_eq!(
            parse_event(r#"{"event":"pane_closed","pane_id":"terminal_4","tab_id":1}"#),
            Some(ZEvent::PaneClosed { pane: Some(4) })
        );
        assert_eq!(
            parse_event(r#"{"event":"client_attached","client_id":21,"is_web_client":false}"#),
            Some(ZEvent::ClientAttached { client: 21 })
        );
        assert_eq!(
            parse_event(r#"{"event":"client_detached","client_id":21}"#),
            Some(ZEvent::ClientDetached { client: 21 })
        );
    }

    #[test]
    fn junk_is_skipped() {
        for l in ["", "nope", "{}", r#"{"event":"mode_changed"}"#, r#"{"event":"tab_focused"}"#, "[1,2]"] {
            assert_eq!(parse_event(l), None, "{l}");
        }
    }

    #[test]
    fn list_panes_and_run() {
        let j = r#"[{"id":0,"is_plugin":false,"title":"main","tab_id":0,"exited":false},
                    {"id":2,"is_plugin":true,"title":"bar","tab_id":0},
                    {"id":3,"is_plugin":false,"title":"x [abcd1234]","tab_id":1,"exited":true},
                    {"id":4,"is_plugin":false,"title":"y [abcd1235]","tab_id":1,"attention":{"status":"NeedsYou","ignore_output":false}}]"#;
        let p = parse_list_panes(j).unwrap();
        assert_eq!(p[0], PaneInfo { id: 0, tab: 0, title: "main".into(), ..Default::default() });
        assert_eq!(
            p[1],
            PaneInfo {
                id: 4,
                tab: 1,
                title: "y [abcd1235]".into(),
                status: "NeedsYou".into(),
                ignore_output: Some(false)
            }
        );
        assert_eq!(p.len(), 2);
        assert_eq!(parse_list_panes(""), None);
        assert_eq!(parse_created("terminal_12\n"), Some(12));
        assert_eq!(parse_created("plugin_1"), None);
        assert_eq!(parse_created(""), None);
    }

    proptest::proptest! {
        #[test]
        fn never_panics(s in ".*") {
            let _ = parse_event(&s);
            let _ = parse_list_panes(&s);
            let _ = parse_created(&s);
        }
    }
}

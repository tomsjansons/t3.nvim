//! Zellij CLI helpers, pane identity, and the escape codes its attention tracker (inbox) reads.
use crate::util::*;
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

pub const CHATS_PLACEHOLDER: &str = "T3 chats";

pub fn tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[([0-9a-f]{8})\]\s*$").unwrap())
}

pub fn pane_tag(title: &str) -> Option<String> {
    tag_re().captures(title).map(|m| m[1].to_string())
}

pub fn in_zellij() -> bool {
    std::env::var("ZELLIJ").map(|v| !v.is_empty()).unwrap_or(false)
}

pub fn zj<S: AsRef<str>>(args: &[S]) -> String {
    Command::new("zellij")
        .args(args.iter().map(|a| a.as_ref()))
        .stdin(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

pub fn zj_json<S: AsRef<str>>(args: &[S]) -> Vec<Value> {
    let out = zj(args);
    let out = if out.is_empty() { "[]".to_string() } else { out };
    match serde_json::from_str::<Value>(&out) {
        Ok(Value::Array(a)) => a,
        _ => vec![],
    }
}

pub fn list_panes() -> Vec<Value> {
    zj_json(&["action", "list-panes", "-a", "-j"])
}

fn prompt(args: &[&str], input: Option<&str>) -> Option<String> {
    let mut child = Command::new("zellij")
        .args(args)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::inherit() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    if let (Some(i), Some(mut stdin)) = (input, child.stdin.take()) {
        let _ = stdin.write_all(i.as_bytes());
    }
    let out = child.wait_with_output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !s.is_empty()).then_some(s)
}

pub fn prompt_choose(title: &str, items: &[String]) -> Option<String> {
    prompt(&["prompt", "choose", "--title", title], Some(&items.join("\n")))
}

pub fn prompt_input(title: &str, label: &str) -> Option<String> {
    prompt(&["prompt", "input", "--title", title, label, "--required"], None)
}

pub fn pane_name(t: &Obj) -> String {
    let glyph = style(t.st("state")).glyph;
    let mut title = squash(t.s("title").unwrap_or("untitled"));
    if clen(&title) > 44 {
        title = take(&title, 43) + "…";
    }
    let where_ = if t.b("env_local") { String::new() } else { format!("{}: ", t.st("env_label")) };
    format!("{glyph} {where_}{title} [{}]", t.st("tag"))
}

pub fn pane_id(p: &Value) -> String {
    match p.get("id") {
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
        None => String::new(),
    }
}

/// pane tag -> pane info, for the panes t3z opened.
pub fn thread_panes() -> HashMap<String, Value> {
    let mut out = HashMap::new();
    for p in list_panes() {
        if p.b("is_plugin") || p.b("exited") {
            continue;
        }
        if let Some(tag) = pane_tag(p.st("title")) {
            out.insert(tag, p);
        }
    }
    out
}

// ── inbox signals (`zellij setup --dump-config`, "attention") ──────────────
type Sink = Box<dyn Fn(&str) + Send + Sync>;

fn sink() -> &'static Mutex<Option<Sink>> {
    static S: OnceLock<Mutex<Option<Sink>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(None))
}

/// The nvim bridge swaps the terminal for a JSON event.
pub fn set_osc_sink(f: Sink) {
    *sink().lock().unwrap() = Some(f);
}

pub fn osc(seq: &str) {
    let s = sink().lock().unwrap();
    match s.as_ref() {
        Some(f) => f(seq),
        None => {
            let mut out = std::io::stdout().lock();
            let _ = write!(out, "\x1b]{seq}\x07");
            let _ = out.flush();
        }
    }
}

pub fn signal_turn_start(label: &str) {
    osc("133;A");
    osc("133;B");
    osc(&format!("133;E;{}", label.replace(';', ",")));
    osc("133;C");
}

pub fn signal_turn_end(ok: bool) {
    osc(&format!("133;D;{}", if ok { 0 } else { 1 }));
    osc("133;A");
}

pub fn signal_needs_you(title: &str, body: &str) {
    let clean = |s: &str| take(&s.chars().map(|ch| if ch == ';' || (ch as u32) < 0x20 { ' ' } else { ch }).collect::<String>(), 200);
    osc(&format!("777;notify;{};{}", clean(title), clean(body)));
}

/// Raise one inbox signal from this pane. [`Attention::Bell`] is the caller's (it knows where
/// its terminal is); [`Attention::Clear`] has no escape code (TODO(07): `mark-pane-seen`).
pub fn signal(a: &t3z_signals::Attention) {
    use t3z_signals::Attention::*;
    match a {
        TurnStart { label } => signal_turn_start(label),
        TurnEnd { ok } => signal_turn_end(*ok),
        NeedsYou { title, body } => signal_needs_you(title, body),
        Bell | Clear => {}
    }
}

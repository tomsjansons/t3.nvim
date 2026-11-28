//! The local T3 server's MCP endpoint (streamable HTTP, JSON-RPC), sign-in, and thread states.
use crate::util::*;
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::sync::Mutex;
use std::time::Duration;

pub const ACTIVE: &[&str] = &["preparing", "queued", "starting", "running"];
pub const LEGACY_PER_PROJECT: i64 = 30; // newest threads per project fetched from an older linked server

#[derive(Debug, Clone)]
pub enum T3Error {
    NeedLogin(String),
    Other(String),
}

impl T3Error {
    pub fn msg(&self) -> &str {
        match self {
            T3Error::NeedLogin(m) | T3Error::Other(m) => m,
        }
    }
}

impl std::fmt::Display for T3Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.msg())
    }
}

pub type R<T> = Result<T, T3Error>;

pub fn err<T>(m: impl Into<String>) -> R<T> {
    Err(T3Error::Other(m.into()))
}

pub fn server_origin() -> R<String> {
    let missing = || {
        T3Error::Other("T3 server is not running here (start the T3 app, or `t3 up` for the background service)".into())
    };
    let raw = std::fs::read_to_string(t3_home().join("userdata/server-runtime.json")).map_err(|_| missing())?;
    let rt: Value = serde_json::from_str(&raw).map_err(|_| missing())?;
    if let Some(o) = rt.s("origin") {
        return Ok(o.to_string());
    }
    match rt.get("port") {
        Some(p) if !p.is_null() => Ok(format!("http://127.0.0.1:{p}")),
        _ => Err(missing()),
    }
}

pub fn save_token(tok: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    std::fs::create_dir_all(conf_dir())?;
    let path = token_file();
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    f.write_all(format!("{tok}\n").as_bytes())
}

fn http_json(r: Result<ureq::Response, ureq::Error>, what: &str) -> R<Value> {
    match r {
        Ok(resp) => resp.into_json::<Value>().map_err(|e| T3Error::Other(format!("{what}: {e}"))),
        Err(ureq::Error::Status(code, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            err(format!("{what}: HTTP {code} {}", take(body.trim(), 200)))
        }
        Err(e) => err(format!("{what}: {e}")),
    }
}

/// MCP OAuth (PKCE) against the local T3 server: you approve t3z in T3's page and pick its
/// access. Pick "Full access": threads running in full-access mode only take messages from
/// clients allowed that much. The token lasts 30 days.
pub fn login(open_browser: bool) -> R<String> {
    use base64::Engine;
    use sha2::Digest;
    let origin = server_origin()?.trim_end_matches('/').to_string();
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(20)).build();
    let meta = http_json(agent.get(&format!("{origin}/.well-known/oauth-authorization-server")).call(), "oauth metadata")?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| T3Error::Other(e.to_string()))?;
    let port = listener.local_addr().map_err(|e| T3Error::Other(e.to_string()))?.port();
    let redirect = format!("http://127.0.0.1:{port}/callback");
    let reg = http_json(
        agent.post(meta.st("registration_endpoint")).send_json(json!({
            "client_name": format!("t3z ({})", hostname()), "redirect_uris": [redirect],
            "grant_types": ["authorization_code"], "response_types": ["code"],
            "token_endpoint_auth_method": "none"})),
        "client registration",
    )?;
    let client_id = reg.st("client_id").to_string();
    let verifier = random_urlsafe(48);
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()));
    let state = random_urlsafe(16);
    let mut url = url::Url::parse(meta.st("authorization_endpoint")).map_err(|e| T3Error::Other(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &redirect)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state)
        .append_pair("scope", "orchestration:read orchestration:operate")
        .append_pair("resource", &format!("{origin}/mcp"));
    println!("Approve t3z in T3 (choose Full access so it can message full-access threads):\n  {url}");
    if open_browser {
        xdg_open(url.as_str());
    }
    // the loopback redirect: wait up to 5 minutes for the browser to come back with a code
    listener.set_nonblocking(true).ok();
    let deadline = std::time::Instant::now() + Duration::from_secs(300);
    let mut got: HashMap<String, String> = HashMap::new();
    while !got.contains_key("code") && !got.contains_key("error") {
        if std::time::Instant::now() > deadline {
            return err("no answer from the browser within 5 minutes");
        }
        let (mut stream, _) = match listener.accept() {
            Ok(s) => s,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        stream.set_nonblocking(false).ok();
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        let mut line = String::new();
        let _ = BufReader::new(&stream).read_line(&mut line);
        let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
        if !path.starts_with("/callback") {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            continue;
        }
        if let Ok(u) = url::Url::parse(&format!("http://127.0.0.1{path}")) {
            for (k, v) in u.query_pairs() {
                got.insert(k.into_owned(), v.into_owned());
            }
        }
        let why = got.get("error_description").or(got.get("error")).cloned().unwrap_or("?".into());
        let text = if got.contains_key("code") {
            "t3z is signed in. You can close this tab.".to_string()
        } else {
            format!("t3z was not approved: {why}")
        };
        let body = format!("<p style='font:16px system-ui;margin:3em'>{}</p>", html_escape(&text));
        let _ = stream.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
    }
    if got.get("state") != Some(&state) || !got.contains_key("code") {
        let why = got.get("error_description").or(got.get("error")).cloned().unwrap_or("state mismatch".into());
        return err(format!("not approved: {why}"));
    }
    let tok = http_json(
        agent.post(meta.st("token_endpoint")).send_form(&[
            ("grant_type", "authorization_code"),
            ("code", &got["code"]),
            ("redirect_uri", &redirect),
            ("client_id", &client_id),
            ("code_verifier", &verifier),
            ("resource", &format!("{origin}/mcp")),
        ]),
        "token",
    )?;
    let tok = tok.st("access_token").to_string();
    if tok.is_empty() {
        return err("token endpoint returned no access_token");
    }
    save_token(&tok).map_err(|e| T3Error::Other(format!("saving the token: {e}")))?;
    Ok(tok)
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[derive(Clone)]
pub struct Env {
    pub id: String,
    pub label: String,
    pub local: bool,
}

struct Session {
    sid: Option<String>,
    n: u64,
}

/// Minimal MCP (streamable HTTP) client for the local T3 server. Thread-safe (calls are serialized).
pub struct T3 {
    pub url: String,
    pub token: String,
    agent: ureq::Agent,
    session: Mutex<Session>,
    pub legacy: Mutex<HashSet<String>>, // linked environments on an older T3 server
    pub skipped: Mutex<HashMap<String, i64>>, // env -> threads that can't be read through the link
}

enum PostErr {
    Status(u16),
    Io(String),
}

impl T3 {
    pub fn new() -> R<T3> {
        let url = server_origin()?.trim_end_matches('/').to_string() + "/mcp";
        let token = std::fs::read_to_string(token_file()).map(|s| s.trim().to_string()).unwrap_or_default();
        Ok(T3 {
            url,
            token,
            agent: ureq::AgentBuilder::new().build(),
            session: Mutex::new(Session { sid: None, n: 0 }),
            legacy: Mutex::new(HashSet::new()),
            skipped: Mutex::new(HashMap::new()),
        })
    }

    fn post(&self, s: &mut Session, body: &Value, timeout: f64) -> Result<Option<Value>, PostErr> {
        let mut req = self
            .agent
            .post(&self.url)
            .timeout(Duration::from_secs_f64(timeout))
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Content-Type", "application/json")
            .set("Accept", "application/json, text/event-stream");
        if let Some(sid) = &s.sid {
            req = req.set("Mcp-Session-Id", sid);
        }
        let resp = match req.send_string(&body.to_string()) {
            Ok(r) => r,
            Err(ureq::Error::Status(code, _)) => return Err(PostErr::Status(code)),
            Err(e) => return Err(PostErr::Io(e.to_string())),
        };
        if let Some(sid) = resp.header("Mcp-Session-Id") {
            s.sid = Some(sid.to_string());
        }
        let ct = resp.header("Content-Type").unwrap_or("").to_string();
        let mut raw = resp.into_string().map_err(|e| PostErr::Io(e.to_string()))?;
        if ct.contains("event-stream") {
            raw = raw
                .lines()
                .filter_map(|l| l.strip_prefix("data:"))
                .map(|l| l.trim())
                .collect::<Vec<_>>()
                .join("\n");
        }
        if raw.trim().is_empty() {
            return Ok(None);
        }
        serde_json::from_str(&raw).map(Some).map_err(|e| PostErr::Io(e.to_string()))
    }

    fn init(&self, s: &mut Session, timeout: f64) -> Result<(), PostErr> {
        s.sid = None;
        self.post(
            s,
            &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
                    "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                               "clientInfo": {"name": "t3z", "version": "2"}}}),
            timeout,
        )?;
        self.post(s, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), timeout)?;
        Ok(())
    }

    pub fn call(&self, tool: &str, args: Value) -> R<Obj> {
        self.call_t(tool, 60.0, args)
    }

    /// Call an MCP tool; null arguments are dropped. Returns its structuredContent.
    pub fn call_t(&self, tool: &str, timeout: f64, args: Value) -> R<Obj> {
        let mut args = obj(args);
        args.retain(|_, v| !v.is_null());
        let mut r = None;
        {
            let mut s = self.session.lock().unwrap();
            for attempt in 0..3 {
                let res = (|| {
                    if s.sid.is_none() {
                        if self.token.is_empty() {
                            return Err(None);
                        }
                        self.init(&mut s, timeout).map_err(Some)?;
                    }
                    s.n += 1;
                    let body = json!({"jsonrpc": "2.0", "id": s.n, "method": "tools/call",
                                      "params": {"name": tool, "arguments": args}});
                    self.post(&mut s, &body, timeout).map_err(Some)
                })();
                match res {
                    Ok(v) => {
                        r = v;
                        break;
                    }
                    Err(None) => return Err(T3Error::NeedLogin("not signed in: run `t3z login`".into())),
                    Err(Some(PostErr::Status(code))) => {
                        s.sid = None;
                        if code == 401 {
                            // expired (30 days) or revoked
                            return Err(T3Error::NeedLogin("T3 sign-in expired or revoked: run `t3z login`".into()));
                        }
                        if attempt == 2 {
                            return err(format!("{tool}: HTTP {code}"));
                        }
                    }
                    Err(Some(PostErr::Io(e))) => {
                        s.sid = None;
                        if attempt == 2 {
                            return err(format!("{tool}: {e}"));
                        }
                        std::thread::sleep(Duration::from_millis(500 * (attempt + 1)));
                    }
                }
            }
        }
        let r = match r {
            Some(r) if r.get("error").is_none() => r,
            r => {
                let m = r
                    .as_ref()
                    .and_then(|r| r.get("error"))
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("no answer")
                    .to_string();
                return err(format!("{tool}: {m}"));
            }
        };
        let res = r.get("result").cloned().unwrap_or(Value::Null);
        if res.b("isError") {
            let mut text = res
                .arr("content")
                .iter()
                .find_map(|p| p.s("text").map(String::from))
                .unwrap_or_else(|| "failed".into());
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(m) = v.get("message").and_then(|m| m.as_str()) {
                    text = m.to_string();
                }
            }
            return err(text);
        }
        Ok(match res.get("structuredContent") {
            Some(Value::Object(m)) if !m.is_empty() => m.clone(),
            _ => Obj::new(),
        })
    }

    /// (local environment id, [this machine, linked machines...]).
    pub fn environments(&self) -> R<(String, Vec<Env>)> {
        let d = self.call("t3_environment_links", json!({}))?;
        let local = d.st("environmentId").to_string();
        let mut envs = vec![Env { id: local.clone(), label: hostname(), local: true }];
        for l in d.arr("links") {
            let id = l.st("environmentId").to_string();
            let label = l.s("label").map(String::from).unwrap_or_else(|| take(&id, 8));
            envs.push(Env { id, label, local: false });
        }
        Ok((local, envs))
    }

    pub fn projects(&self, env: Option<&str>) -> R<Vec<Obj>> {
        let mut out: Vec<Obj> = vec![];
        let mut cursor = Value::from(0);
        while !cursor.is_null() {
            let d = self.call("t3_project_list", json!({"environmentId": env, "cursor": cursor, "limit": 100}))?;
            out.extend(d.arr("projects").into_iter().map(obj));
            cursor = d.get("nextCursor").cloned().unwrap_or(Value::Null);
        }
        Ok(out.into_iter().filter(|p| !p.b("archivedAt") && !p.b("deletedAt")).collect())
    }

    /// Threads on one machine. `settled`: Some(false) = active only, None = all.
    pub fn threads(&self, env: Option<&str>, settled: Option<bool>, limit: i64, projects: Option<Vec<String>>) -> R<Vec<Obj>> {
        match self.call(
            "t3_thread_list",
            json!({"environmentId": env, "allProjects": true, "settled": settled, "limit": limit}),
        ) {
            Ok(d) => return Ok(d.arr("threads").into_iter().map(obj).collect()),
            Err(e) if e.msg().contains("did not match this version") => {}
            Err(e) => return Err(e),
        }
        // An older linked server: it lacks allProjects, and the odd thread it returns doesn't
        // decode here. Ask project by project, newest first, splitting any page that fails
        // until the thread that breaks it is isolated and skipped.
        let mut skipped = 0;
        fn page(api: &T3, env: Option<&str>, settled: Option<bool>, pid: &str, cursor: i64, n: i64, skipped: &mut i64) -> R<Vec<Obj>> {
            match api.call(
                "t3_thread_list",
                json!({"environmentId": env, "projectId": pid, "settled": settled,
                       "includeSubagents": false, "limit": n, "cursor": cursor}),
            ) {
                Ok(d) => Ok(d.arr("threads").into_iter().map(obj).collect()),
                Err(e) => {
                    if n == 1 {
                        *skipped += 1; // unreadable through the link until that machine runs `t3 update`
                        return Ok(vec![]);
                    }
                    if !e.msg().contains("did not match this version") {
                        return Err(e);
                    }
                    let h = n / 2;
                    let mut a = page(api, env, settled, pid, cursor, h, skipped)?;
                    a.extend(page(api, env, settled, pid, cursor + h, n - h, skipped)?);
                    Ok(a)
                }
            }
        }
        let pids = match projects {
            Some(p) => p,
            None => self.projects(env)?.iter().map(|p| p.st("id").to_string()).collect(),
        };
        let mut out = vec![];
        for pid in pids {
            out.extend(page(self, env, settled, &pid, 0, LEGACY_PER_PROJECT, &mut skipped)?);
        }
        if let Some(e) = env {
            self.legacy.lock().unwrap().insert(e.to_string());
            self.skipped.lock().unwrap().insert(e.to_string(), skipped);
        }
        out.sort_by(|a, b| b.st("updatedAt").cmp(a.st("updatedAt")));
        out.truncate(limit.max(0) as usize);
        Ok(out)
    }
}

// ── thread states ──────────────────────────────────────────────────────────
pub fn thread_state(t: &Obj) -> &'static str {
    let st = t.st("status");
    if t.i("pendingRequestCount") > 0 {
        return "needs_you";
    }
    if ACTIVE.contains(&st) {
        return "running";
    }
    if t.b("settled") || t.b("archived") {
        return "settled";
    }
    // newer servers report waits directly (status "waiting": the turn ended, background work is
    // pending); for older ones `_tail` comes from the thread's last items
    if st == "waiting" || t.b("pendingBackgroundTasks") || t.b("blockedOnThreadWait") || t.st("_tail") == "waiting" {
        return "waiting";
    }
    if t.st("_tail") == "limited" {
        return "limited";
    }
    if st == "failed" {
        return "failed";
    }
    if ["completed", "cancelled", "interrupted", "rolled_back"].contains(&st) {
        return "done";
    }
    "idle"
}

const WAIT_TOOLS: &[&str] = &["t3_background_wait", "t3_thread_wait"];

/// For servers that don't report waits (0.1.6), from a thread's last items:
/// "limited" if its latest turn hit a usage limit; "waiting" if background tasks or another
/// thread it waits on are still pending. That can outlast the turn that started them: a Monitor
/// wakes the thread, the turn ends, and T3 keeps it Waiting until the task stops.
pub fn tail_state(items: &[Value], run_id: Option<&str>) -> Option<&'static str> {
    use regex::Regex;
    use std::sync::OnceLock;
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
            return Some("limited");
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
    waiting.then_some("waiting")
}

/// Older server, finished turn, not settled, touched in the last week.
pub fn needs_tail(t: &Obj) -> bool {
    if t.contains_key("pendingBackgroundTasks") || t.b("settled") || ACTIVE.contains(&t.st("status")) {
        return false;
    }
    match parse_iso(t.s("updatedAt")) {
        Some(d) => Utc::now() - d < chrono::Duration::days(7),
        None => false,
    }
}

pub fn norm(t: &Obj, env: &Env) -> Obj {
    let mut t = t.clone();
    t.insert("env".into(), env.id.clone().into());
    t.insert("env_label".into(), env.label.clone().into());
    t.insert("env_local".into(), env.local.into());
    let state = thread_state(&t);
    t.insert("state".into(), state.into());
    let tag = short(&env.id, t.st("threadId"));
    t.insert("tag".into(), tag.into());
    t
}

pub fn set_state(t: &mut Obj) {
    let s = thread_state(t);
    t.insert("state".into(), s.into());
}

pub fn set_tail(t: &mut Obj, tail: Option<&str>) {
    t.insert("_tail".into(), tail.map(Value::from).unwrap_or(Value::Null));
}

/// pending request ids, however the server spells the list
pub fn request_ids(lst: &Obj) -> Vec<String> {
    let v = ["requests", "requestIds", "pending"]
        .iter()
        .map(|k| lst.arr(k))
        .find(|a| !a.is_empty())
        .unwrap_or_default();
    v.iter()
        .filter_map(|r| match r {
            Value::String(s) => Some(s.clone()),
            _ => r.s("requestId").or(r.s("id")).map(String::from),
        })
        .collect()
}

pub fn request_questions(req: &Obj) -> Vec<Value> {
    let q = req.arr("questions");
    if !q.is_empty() {
        return q;
    }
    req.get("request").map(|r| r.arr("questions")).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn waiting_is_not_needs_you() {
        let t = |v: Value| thread_state(&obj(v));
        // 0.1.13: turn ended, a background task is pending
        assert_eq!(t(json!({"status": "waiting", "pendingBackgroundTasks": [{}], "blockedOnThreadWait": false})), "waiting");
        assert_eq!(t(json!({"status": "waiting"})), "waiting");
        assert_eq!(t(json!({"status": "waiting", "pendingRequestCount": 1})), "needs_you");
        assert_eq!(t(json!({"status": "running", "pendingRequestCount": 2})), "needs_you");
        assert_eq!(t(json!({"status": "waiting", "settled": true})), "settled");
        assert_eq!(t(json!({"status": "completed", "blockedOnThreadWait": true})), "waiting");
    }
}

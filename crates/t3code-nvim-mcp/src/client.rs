//! [`T3`]: the MCP client (streamable HTTP, JSON-RPC) for one T3 server.
use crate::error::{T3Error, R};
use crate::paths::{read_token, server_origin};
use crate::T3Api;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;
use t3code_nvim_model::{obj, Get, Obj};

struct Session {
    sid: Option<String>,
    n: u64,
}

enum PostErr {
    Status(u16),
    Io(String),
}

/// Minimal MCP (streamable HTTP) client for a T3 server. Thread-safe; calls are serialized, so
/// the daemon keeps a few per environment.
pub struct T3 {
    /// The `/mcp` endpoint.
    pub url: String,
    /// The bearer token (`""` when not signed in).
    pub token: String,
    agent: ureq::Agent,
    session: Mutex<Session>,
    /// Pause before retry n is `retry_backoff * n` (500 ms by default).
    pub retry_backoff: Duration,
    /// Linked environments found to run an older T3 server ([`T3::threads`]).
    pub legacy: Mutex<HashSet<String>>,
    /// env → threads that can't be read through the link ([`T3::threads`]).
    pub skipped: Mutex<HashMap<String, i64>>,
}

impl T3 {
    /// A client for the local server, with the saved token.
    pub fn new() -> R<T3> {
        let url = server_origin()?.trim_end_matches('/').to_string() + "/mcp";
        Ok(T3::connect(url, read_token()))
    }

    /// A client for this `/mcp` URL and token.
    pub fn connect(url: impl Into<String>, token: impl Into<String>) -> T3 {
        T3 {
            url: url.into(),
            token: token.into(),
            agent: ureq::AgentBuilder::new().build(),
            session: Mutex::new(Session { sid: None, n: 0 }),
            retry_backoff: Duration::from_millis(500),
            legacy: Mutex::new(HashSet::new()),
            skipped: Mutex::new(HashMap::new()),
        }
    }

    /// The server's origin (the URL without `/mcp`), for upload URLs given relative to it.
    pub fn origin(&self) -> &str {
        self.url.strip_suffix("/mcp").unwrap_or(&self.url)
    }

    fn post(&self, s: &mut Session, body: &Value, timeout: Duration) -> Result<Option<Value>, PostErr> {
        let mut req = self
            .agent
            .post(&self.url)
            .timeout(timeout)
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
            raw = sse_data(&raw);
        }
        if raw.trim().is_empty() {
            return Ok(None);
        }
        serde_json::from_str(&raw).map(Some).map_err(|e| PostErr::Io(e.to_string()))
    }

    fn init(&self, s: &mut Session, timeout: Duration) -> Result<(), PostErr> {
        s.sid = None;
        self.post(
            s,
            &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
                    "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                               "clientInfo": {"name": "t3code-nvim", "version": "2"}}}),
            timeout,
        )?;
        self.post(s, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), timeout)?;
        Ok(())
    }

    /// One `tools/call` round trip with session (re)initialisation and up to three attempts:
    /// a lost session or a failed request starts a new session; 401 means sign in again.
    fn round_trip(&self, tool: &str, args: &Obj, timeout: Duration) -> R<Option<Value>> {
        let mut s = self.session.lock().unwrap_or_else(|p| p.into_inner());
        for attempt in 0..3u32 {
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
                Ok(v) => return Ok(v),
                Err(None) => return Err(T3Error::NeedLogin("not signed in: run `t3code-nvim login`".into())),
                Err(Some(PostErr::Status(code))) => {
                    s.sid = None;
                    if code == 401 {
                        // expired (30 days) or revoked
                        return Err(T3Error::NeedLogin(
                            "T3 sign-in expired or revoked: run `t3code-nvim login`".into(),
                        ));
                    }
                    if attempt == 2 {
                        return Err(T3Error::Transport(format!("{tool}: HTTP {code}")));
                    }
                }
                Err(Some(PostErr::Io(e))) => {
                    s.sid = None;
                    if attempt == 2 {
                        return Err(T3Error::Transport(format!("{tool}: {e}")));
                    }
                    std::thread::sleep(self.retry_backoff * (attempt + 1));
                }
            }
        }
        unreachable!("the third attempt returns")
    }
}

impl T3Api for T3 {
    /// Call an MCP tool; null arguments are dropped. Returns its `structuredContent`.
    fn call(&self, tool: &str, args: Value, timeout: Duration) -> R<Obj> {
        let mut args = obj(args);
        args.retain(|_, v| !v.is_null());
        let r = self.round_trip(tool, &args, timeout)?;
        tool_result(tool, r)
    }
}

/// The `data:` lines of an SSE body, joined.
fn sse_data(raw: &str) -> String {
    raw.lines().filter_map(|l| l.strip_prefix("data:")).map(|l| l.trim()).collect::<Vec<_>>().join("\n")
}

/// A `tools/call` response → its `structuredContent`, or the error it carries.
fn tool_result(tool: &str, r: Option<Value>) -> R<Obj> {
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
            return Err(T3Error::from_tool(tool, format!("{tool}: {m}")));
        }
    };
    let res = r.get("result").cloned().unwrap_or(Value::Null);
    if res.b("isError") {
        let mut text =
            res.arr("content").iter().find_map(|p| p.s("text").map(String::from)).unwrap_or_else(|| "failed".into());
        let mut code = None;
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            code = v.get("code").and_then(|c| c.as_str()).map(String::from);
            if let Some(m) = v.get("message").and_then(|m| m.as_str()) {
                text = m.to_string();
            }
        }
        return Err(T3Error::from_tool_code(tool, code.as_deref(), text));
    }
    Ok(match res.get("structuredContent") {
        Some(Value::Object(m)) if !m.is_empty() => m.clone(),
        _ => Obj::new(),
    })
}

/// A JSON body from a plain HTTP call (OAuth endpoints).
pub(crate) fn http_json(r: Result<ureq::Response, ureq::Error>, what: &str) -> R<Value> {
    match r {
        Ok(resp) => resp.into_json::<Value>().map_err(|e| T3Error::Transport(format!("{what}: {e}"))),
        Err(ureq::Error::Status(code, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            Err(T3Error::Transport(format!("{what}: HTTP {code} {}", t3code_nvim_model::text::take(body.trim(), 200))))
        }
        Err(e) => Err(T3Error::Transport(format!("{what}: {e}"))),
    }
}

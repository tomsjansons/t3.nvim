//! An in-process fake T3 server: MCP streamable HTTP on a loopback port, enough of OAuth for
//! [`crate::login_flow`], and an upload sink. Tools answer with canned replies or closures.
//!
//! ```ignore
//! let srv = FakeMcp::start("tok");
//! srv.reply("t3_environment_links", json!({"environmentId": "e1", "links": []}));
//! let api = srv.client();
//! ```
use crate::client::T3;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3code_nvim_model::{Get, Obj};

/// How a tool answers.
#[derive(Clone, Debug)]
pub enum ToolReply {
    /// Success with this `structuredContent`.
    Ok(Value),
    /// `isError: true` with this text.
    ToolError(String),
    /// A JSON-RPC error object with this message.
    RpcError(String),
    /// This HTTP status, no body.
    Status(u16),
    /// A body that isn't JSON.
    Garbage,
}

/// A closure that answers a tool from its arguments.
pub type ToolFn = Arc<dyn Fn(&Obj) -> ToolReply + Send + Sync>;

/// One `tools/call` the fake received.
#[derive(Clone, Debug)]
pub struct Call {
    /// The tool.
    pub tool: String,
    /// Its arguments.
    pub args: Obj,
    /// The `Mcp-Session-Id` it came with.
    pub session: Option<String>,
}

/// One POST outside `/mcp` and OAuth: an attachment upload.
#[derive(Clone, Debug)]
pub struct Upload {
    /// The request path.
    pub path: String,
    /// Its `Content-Type`.
    pub content_type: String,
    /// Its `Authorization`.
    pub auth: String,
    /// The bytes.
    pub body: Vec<u8>,
}

/// The fake's state; tests read and change it through [`FakeMcp::with`].
#[derive(Default)]
pub struct FakeState {
    /// The bearer token it accepts (anything else gets 401).
    pub token: String,
    /// Answer `/mcp` with `text/event-stream` instead of JSON.
    pub sse: bool,
    /// Tool handlers.
    pub tools: HashMap<String, ToolFn>,
    /// Session ids handed out, in order.
    pub sessions: Vec<String>,
    /// Sessions it has forgotten (calls with them get 404, as after a server restart).
    pub dead: HashSet<String>,
    /// `initialize` requests seen.
    pub inits: usize,
    /// `tools/call`s seen.
    pub calls: Vec<Call>,
    /// Uploads seen.
    pub uploads: Vec<Upload>,
    /// HTTP statuses to answer the next `/mcp` posts with, before anything else.
    pub fail_next: VecDeque<u16>,
    /// The OAuth token requests seen (form fields).
    pub token_requests: Vec<HashMap<String, String>>,
    /// The client registration bodies seen.
    pub registrations: Vec<Value>,
}

/// A running fake server; stops when dropped.
pub struct FakeMcp {
    /// Where it listens.
    pub addr: SocketAddr,
    state: Arc<Mutex<FakeState>>,
    stop: Arc<AtomicBool>,
}

/// The authorization code the fake's OAuth accepts.
pub const FAKE_CODE: &str = "fake-code";
/// The token its OAuth hands out.
pub const FAKE_OAUTH_TOKEN: &str = "fake-oauth-token";

impl FakeMcp {
    /// Start one that accepts `token`.
    pub fn start(token: &str) -> FakeMcp {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(FakeState { token: token.into(), ..Default::default() }));
        let stop = Arc::new(AtomicBool::new(false));
        let (st, sp) = (state.clone(), stop.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                if sp.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(conn) = conn else { continue };
                let st = st.clone();
                std::thread::spawn(move || serve(conn, addr, &st));
            }
        });
        FakeMcp { addr, state, stop }
    }

    /// `http://127.0.0.1:<port>`.
    pub fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The `/mcp` URL.
    pub fn url(&self) -> String {
        self.origin() + "/mcp"
    }

    /// A [`T3`] client for it, with its token and no retry pauses.
    pub fn client(&self) -> T3 {
        let mut t = T3::connect(self.url(), self.with(|s| s.token.clone()));
        t.retry_backoff = Duration::ZERO;
        t
    }

    /// Read or change the state.
    pub fn with<R>(&self, f: impl FnOnce(&mut FakeState) -> R) -> R {
        f(&mut self.state.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// Answer `tool` with a closure.
    pub fn on(&self, tool: &str, f: impl Fn(&Obj) -> ToolReply + Send + Sync + 'static) {
        self.with(|s| s.tools.insert(tool.into(), Arc::new(f)));
    }

    /// Answer `tool` with this `structuredContent`, always.
    pub fn reply(&self, tool: &str, v: Value) {
        self.on(tool, move |_| ToolReply::Ok(v.clone()));
    }

    /// The tool calls so far.
    pub fn calls(&self) -> Vec<Call> {
        self.with(|s| s.calls.clone())
    }

    /// The calls of one tool so far.
    pub fn calls_of(&self, tool: &str) -> Vec<Call> {
        self.calls().into_iter().filter(|c| c.tool == tool).collect()
    }

    /// Forget every session (the next call gets 404 and must re-initialise).
    pub fn expire_sessions(&self) {
        self.with(|s| {
            let all = s.sessions.clone();
            s.dead.extend(all)
        });
    }
}

impl Drop for FakeMcp {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
    }
}

struct HttpReq {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl HttpReq {
    fn header(&self, k: &str) -> &str {
        self.headers.get(k).map(String::as_str).unwrap_or("")
    }
}

struct HttpResp {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResp {
    fn status(status: u16) -> HttpResp {
        HttpResp { status, headers: vec![], body: vec![] }
    }

    fn json(v: &Value) -> HttpResp {
        HttpResp {
            status: 200,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: v.to_string().into_bytes(),
        }
    }
}

fn read_req(conn: &TcpStream) -> Option<HttpReq> {
    let mut r = BufReader::new(conn);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next()?.to_string(), parts.next()?.to_string());
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).ok()? == 0 {
            break;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let n = headers.get("content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    let mut body = vec![0; n];
    r.read_exact(&mut body).ok()?;
    Some(HttpReq { method, path, headers, body })
}

fn serve(mut conn: TcpStream, addr: SocketAddr, st: &Mutex<FakeState>) {
    conn.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let Some(req) = read_req(&conn) else { return };
    let resp = route(&req, addr, st);
    let reason = match resp.status {
        200 => "OK",
        202 => "Accepted",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Status",
    };
    let mut out = format!("HTTP/1.1 {} {reason}\r\n", resp.status);
    for (k, v) in &resp.headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str(&format!("Content-Length: {}\r\nConnection: close\r\n\r\n", resp.body.len()));
    let _ = conn.write_all(out.as_bytes());
    let _ = conn.write_all(&resp.body);
    let _ = conn.flush();
}

fn form(body: &[u8]) -> HashMap<String, String> {
    url::form_urlencoded::parse(body).map(|(k, v)| (k.into_owned(), v.into_owned())).collect()
}

fn route(req: &HttpReq, addr: SocketAddr, st: &Mutex<FakeState>) -> HttpResp {
    let origin = format!("http://{addr}");
    let lock = || st.lock().unwrap_or_else(|p| p.into_inner());
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/.well-known/oauth-authorization-server") => HttpResp::json(&json!({
            "issuer": origin,
            "authorization_endpoint": format!("{origin}/authorize"),
            "token_endpoint": format!("{origin}/token"),
            "registration_endpoint": format!("{origin}/register"),
        })),
        ("POST", "/register") => {
            let v: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            lock().registrations.push(v);
            HttpResp::json(&json!({"client_id": "fake-client"}))
        }
        ("POST", "/token") => {
            let f = form(&req.body);
            let ok = f.get("code").map(String::as_str) == Some(FAKE_CODE) && f.contains_key("code_verifier");
            lock().token_requests.push(f);
            if ok {
                HttpResp::json(&json!({"access_token": FAKE_OAUTH_TOKEN, "token_type": "Bearer"}))
            } else {
                HttpResp { status: 400, ..HttpResp::json(&json!({"error": "invalid_grant"})) }
            }
        }
        ("POST", "/mcp") => mcp(req, st),
        ("POST", path) => {
            let mut s = lock();
            if req.header("authorization") != format!("Bearer {}", s.token) {
                return HttpResp::status(401);
            }
            s.uploads.push(Upload {
                path: path.into(),
                content_type: req.header("content-type").into(),
                auth: req.header("authorization").into(),
                body: req.body.clone(),
            });
            HttpResp::json(&json!({}))
        }
        _ => HttpResp::status(404),
    }
}

fn mcp(req: &HttpReq, st: &Mutex<FakeState>) -> HttpResp {
    let mut guard = st.lock().unwrap_or_else(|p| p.into_inner());
    let s = &mut *guard;
    if let Some(code) = s.fail_next.pop_front() {
        return HttpResp::status(code);
    }
    if req.header("authorization") != format!("Bearer {}", s.token) {
        return HttpResp::status(401);
    }
    let Ok(msg) = serde_json::from_slice::<Value>(&req.body) else { return HttpResp::status(400) };
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let session = Some(req.header("mcp-session-id").to_string()).filter(|s| !s.is_empty());
    let answer = |s: &FakeState, body: Value, extra: Vec<(String, String)>| {
        let mut r = if s.sse {
            HttpResp {
                status: 200,
                headers: vec![("Content-Type".into(), "text/event-stream".into())],
                body: format!("event: message\ndata: {body}\n\n").into_bytes(),
            }
        } else {
            HttpResp::json(&body)
        };
        r.headers.extend(extra);
        r
    };
    match msg.st("method") {
        "initialize" => {
            s.inits += 1;
            let sid = format!("session-{}", s.sessions.len() + 1);
            s.sessions.push(sid.clone());
            let body = json!({"jsonrpc": "2.0", "id": id, "result": {
                "protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake-t3", "version": "0"}}});
            answer(s, body, vec![("Mcp-Session-Id".into(), sid)])
        }
        "notifications/initialized" => HttpResp::status(202),
        "tools/call" => {
            let known = session.as_ref().is_some_and(|sid| s.sessions.contains(sid) && !s.dead.contains(sid));
            if !known {
                return HttpResp::status(404);
            }
            let p = msg.get("params").cloned().unwrap_or(Value::Null);
            let tool = p.st("name").to_string();
            let args = p.get("arguments").and_then(|a| a.as_object()).cloned().unwrap_or_default();
            s.calls.push(Call { tool: tool.clone(), args: args.clone(), session });
            // the handler runs unlocked, so it may use FakeMcp::with itself
            let handler = s.tools.get(&tool).cloned();
            drop(guard);
            let reply = match handler {
                Some(f) => f(&args),
                None => ToolReply::ToolError(format!("unknown tool {tool}")),
            };
            let guard = st.lock().unwrap_or_else(|p| p.into_inner());
            let s = &*guard;
            let body = match reply {
                ToolReply::Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": {
                    "structuredContent": v, "content": [{"type": "text", "text": v.to_string()}]}}),
                ToolReply::ToolError(m) => json!({"jsonrpc": "2.0", "id": id, "result": {
                    "isError": true, "content": [{"type": "text", "text": m}]}}),
                ToolReply::RpcError(m) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32603, "message": m}}),
                ToolReply::Status(code) => return HttpResp::status(code),
                ToolReply::Garbage => {
                    return HttpResp {
                        status: 200,
                        headers: vec![("Content-Type".into(), "application/json".into())],
                        body: b"<html>not json".to_vec(),
                    }
                }
            };
            answer(s, body, vec![])
        }
        _ => answer(
            s,
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "no such method"}}),
            vec![],
        ),
    }
}

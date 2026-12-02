//! t3code-nvim's client for T3's WebSocket RPC: what the T3 apps speak, for the few things
//! T3's MCP endpoint doesn't offer (answering secret requests).
//!
//! The protocol (see `docs/t3rpc-findings.md`): mint a ticket with
//! `POST /api/auth/websocket-ticket/rpc` (bearer token, ~60 s, one use), open
//! `/ws?orchestrationProtocol=2&wsTicket=…`, then Effect RPC JSON messages, a text frame
//! holding one message or an array of them: `Request{id, tag, payload, headers}` out,
//! `Exit{requestId, exit}` back (plus `Chunk`s for streams, which must be `Ack`ed, and `Pong`
//! heartbeats).
//!
//! **Credential.** T3 refuses MCP OAuth sessions everywhere but `/mcp`, so this needs a
//! *standard* client session: a bearer token from `t3 auth session issue` on the server's
//! machine ([`issue_token`]). t3code-nvim keeps it apart from the MCP token.
//!
//! [`Rpc::call`] is one connection per call: the calls are rare (a person answering a card)
//! and a connection kept open would need its own heartbeats and reconnects for nothing.
//!
//! Nothing here logs: payloads may carry secrets.
pub mod secrets;

#[cfg(any(test, feature = "fake"))]
pub mod fake;
#[cfg(test)]
mod tests;

use serde_json::{json, Value};
use std::io::ErrorKind as IoKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};
use tungstenite::{client::IntoClientRequest, Message, WebSocket};

/// Why a call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RpcError {
    /// No token, or T3 refused it (expired, revoked, missing a scope): issue a new one.
    Unauthorized(String),
    /// T3 couldn't be reached, or the connection broke or timed out.
    Transport(String),
    /// The method failed: T3's tagged error (`SecretRequestError`, …), its `reason` when it
    /// has one, and its text.
    Failed { tag: String, reason: Option<String>, message: String },
    /// T3 answered something this client doesn't understand.
    Protocol(String),
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RpcError::Unauthorized(m) | RpcError::Transport(m) | RpcError::Protocol(m) => f.write_str(m),
            RpcError::Failed { message, .. } => f.write_str(message),
        }
    }
}

impl std::error::Error for RpcError {}

/// A result of this crate.
pub type R<T> = Result<T, RpcError>;

/// One T3 server and the token to use there.
#[derive(Clone)]
pub struct Rpc {
    /// `http://host:port` (no trailing slash). Only plain `http://` (the local server).
    pub origin: String,
    /// A standard client session's bearer token.
    pub token: String,
}

impl std::fmt::Debug for Rpc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rpc").field("origin", &self.origin).finish_non_exhaustive()
    }
}

/// The id of the one request a connection makes.
const REQ: &str = "1";

impl Rpc {
    /// A client for `origin` with `token`.
    pub fn new(origin: impl Into<String>, token: impl Into<String>) -> Rpc {
        Rpc { origin: origin.into().trim_end_matches('/').to_string(), token: token.into() }
    }

    /// Call `method` with `payload` and wait up to `timeout` for its result (`Success`'s
    /// value, `null` when it has none).
    pub fn call(&self, method: &str, payload: Value, timeout: Duration) -> R<Value> {
        if self.token.trim().is_empty() {
            return Err(RpcError::Unauthorized("no T3 session for t3code-nvim".into()));
        }
        let deadline = Instant::now() + timeout;
        let host = self
            .origin
            .strip_prefix("http://")
            .ok_or_else(|| RpcError::Transport(format!("{}: only http:// T3 servers are supported", self.origin)))?
            .to_string();
        let ticket = self.ticket(left(deadline)?)?;
        let mut ws = connect(&host, &ticket, deadline)?;
        let req = json!({"_tag": "Request", "id": REQ, "tag": method, "payload": payload, "headers": []});
        let out = send(&mut ws, &req).and_then(|()| wait_exit(&mut ws, deadline));
        let _ = ws.close(None);
        let _ = ws.flush();
        out
    }

    /// A WebSocket ticket (`/api/auth/websocket-ticket/rpc`, the unscoped route on older
    /// servers).
    fn ticket(&self, timeout: Duration) -> R<String> {
        let agent = ureq::AgentBuilder::new().timeout(timeout).build();
        let auth = format!("Bearer {}", self.token.trim());
        for path in ["/api/auth/websocket-ticket/rpc", "/api/auth/websocket-ticket"] {
            let url = format!("{}{path}", self.origin);
            match agent.post(&url).set("authorization", &auth).call() {
                Ok(r) => {
                    let v: Value = r.into_json().map_err(|e| RpcError::Protocol(format!("websocket ticket: {e}")))?;
                    return v
                        .get("ticket")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .ok_or_else(|| RpcError::Protocol("websocket ticket: no ticket in the answer".into()));
                }
                Err(ureq::Error::Status(404, _)) => continue,
                Err(ureq::Error::Status(401 | 403, _)) => {
                    return Err(RpcError::Unauthorized("T3 refused t3code-nvim's session (expired or revoked?)".into()))
                }
                Err(ureq::Error::Status(code, _)) => {
                    return Err(RpcError::Transport(format!("websocket ticket: HTTP {code}")))
                }
                Err(e) => return Err(RpcError::Transport(format!("T3 is not reachable at {}: {e}", self.origin))),
            }
        }
        Err(RpcError::Protocol("this T3 has no websocket tickets (too old?)".into()))
    }
}

fn left(deadline: Instant) -> R<Duration> {
    let d = deadline.saturating_duration_since(Instant::now());
    if d < Duration::from_millis(20) {
        return Err(RpcError::Transport("timed out".into()));
    }
    Ok(d)
}

fn connect(host: &str, ticket: &str, deadline: Instant) -> R<WebSocket<TcpStream>> {
    let addr = host
        .to_socket_addrs()
        .map_err(|e| RpcError::Transport(format!("{host}: {e}")))?
        .next()
        .ok_or_else(|| RpcError::Transport(format!("{host}: no address")))?;
    let stream = TcpStream::connect_timeout(&addr, left(deadline)?)
        .map_err(|e| RpcError::Transport(format!("connecting to {host}: {e}")))?;
    let t = Some(left(deadline)?);
    stream
        .set_read_timeout(t)
        .and_then(|()| stream.set_write_timeout(t))
        .map_err(|e| RpcError::Transport(e.to_string()))?;
    let url = format!("ws://{host}/ws?orchestrationProtocol=2&wsTicket={ticket}&clientSurface=cli&clientDeviceType=desktop&clientOs=linux");
    let req = url.into_client_request().map_err(|e| RpcError::Protocol(format!("websocket request: {e}")))?;
    let (ws, _) = tungstenite::client(req, stream).map_err(|e| match e {
        tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r))
            if matches!(r.status().as_u16(), 401 | 403) =>
        {
            RpcError::Unauthorized("T3 refused t3code-nvim's session (expired or revoked?)".into())
        }
        tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r)) => {
            RpcError::Transport(format!("websocket: HTTP {}", r.status()))
        }
        other => RpcError::Transport(format!("websocket: {other}")),
    })?;
    Ok(ws)
}

fn send(ws: &mut WebSocket<TcpStream>, v: &Value) -> R<()> {
    ws.send(Message::text(v.to_string())).map_err(|e| RpcError::Transport(format!("websocket: {e}")))
}

/// Read until our request's `Exit`, acknowledging chunks on the way.
fn wait_exit(ws: &mut WebSocket<TcpStream>, deadline: Instant) -> R<Value> {
    loop {
        let t = left(deadline)?;
        ws.get_ref().set_read_timeout(Some(t)).map_err(|e| RpcError::Transport(e.to_string()))?;
        let text = match ws.read() {
            Ok(Message::Text(t)) => t,
            Ok(Message::Close(_)) => return Err(RpcError::Transport("T3 closed the connection".into())),
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), IoKind::WouldBlock | IoKind::TimedOut) => {
                return Err(RpcError::Transport("timed out".into()))
            }
            Err(e) => return Err(RpcError::Transport(format!("websocket: {e}"))),
        };
        let v: Value =
            serde_json::from_str(text.as_str()).map_err(|e| RpcError::Protocol(format!("bad frame: {e}")))?;
        let batch = match v {
            Value::Array(a) => a,
            one => vec![one],
        };
        for m in batch {
            match m.get("_tag").and_then(Value::as_str).unwrap_or("") {
                "Exit" if m.get("requestId").map(id_str).as_deref() == Some(REQ) => return exit_of(&m["exit"]),
                "Chunk" => {
                    let rid = m.get("requestId").map(id_str).unwrap_or_default();
                    send(ws, &json!({"_tag": "Ack", "requestId": rid}))?;
                }
                "Defect" => return Err(RpcError::Protocol(format!("T3: {}", short(&m["defect"])))),
                "ClientProtocolError" => {
                    return Err(RpcError::Protocol(format!("T3 refused the message: {}", short(&m["error"]))))
                }
                _ => {}
            }
        }
    }
}

/// A request id as sent (a string, or a number on some servers).
fn id_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// `{_tag: Success, value}` → the value; `{_tag: Failure, cause}` → the first `Fail`'s error.
pub fn exit_of(exit: &Value) -> R<Value> {
    match exit.get("_tag").and_then(Value::as_str) {
        Some("Success") => Ok(exit.get("value").cloned().unwrap_or(Value::Null)),
        Some("Failure") => {
            let causes = match exit.get("cause") {
                Some(Value::Array(a)) => a.clone(),
                Some(one) => vec![one.clone()],
                None => vec![],
            };
            if let Some(err) = causes.iter().find(|c| c["_tag"] == "Fail").map(|c| &c["error"]) {
                return Err(failure(err));
            }
            if let Some(d) = causes.iter().find(|c| c["_tag"] == "Die") {
                return Err(RpcError::Failed {
                    tag: "Die".into(),
                    reason: None,
                    message: format!("T3 failed: {}", short(&d["defect"])),
                });
            }
            Err(RpcError::Transport("T3 interrupted the call".into()))
        }
        _ => Err(RpcError::Protocol(format!("unknown exit: {}", short(exit)))),
    }
}

/// A tagged error as [`RpcError`]: T3's authorization failures are [`RpcError::Unauthorized`].
fn failure(err: &Value) -> RpcError {
    let tag = err.get("_tag").and_then(Value::as_str).unwrap_or("Error").to_string();
    let message = err.get("message").and_then(Value::as_str).map(String::from);
    if tag == "EnvironmentAuthorizationError" || tag == "EnvironmentAuthInvalidError" {
        return RpcError::Unauthorized(message.unwrap_or_else(|| "T3 refused t3code-nvim's session".into()));
    }
    let reason = err.get("reason").and_then(Value::as_str).map(String::from);
    let message = message
        .or_else(|| reason.as_deref().and_then(secrets::reason_message).map(String::from))
        .unwrap_or_else(|| tag.clone());
    RpcError::Failed { tag, reason, message }
}

/// A value for an error message: short, and never a whole payload.
fn short(v: &Value) -> String {
    let s = match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let mut out: String = s.chars().take(200).collect();
    if out.len() < s.len() {
        out.push('…');
    }
    out
}

/// What [`issue_token`] asks for: reading threads (`orchestration.getTurnItem`) and acting on
/// them (`secrets.answerRequest`). Nothing else: no terminals, settings or access control.
pub const SCOPES: [&str; 2] = ["orchestration:read", "orchestration:operate"];

/// How long an issued session lasts.
pub const TTL: &str = "30d";

/// The label the session shows under in T3's Settings → Access.
pub const LABEL: &str = "t3code-nvim (secret requests)";

/// The `t3` CLI: `$T3CODE_HOME/bin/t3` (T3's own wrapper), else `t3` on the `PATH`.
pub fn t3_cli(t3_home: &std::path::Path) -> std::path::PathBuf {
    let own = t3_home.join("bin/t3");
    if own.is_file() {
        own
    } else {
        "t3".into()
    }
}

/// Issue a standard client session on this machine's T3 (`t3 auth session issue`, which
/// writes T3's own database: no browser, no network) and return its bearer token. It shows
/// in T3's Settings → Access as [`LABEL`], where it can be revoked.
pub fn issue_token(cli: &std::path::Path) -> Result<String, String> {
    let mut cmd = std::process::Command::new(cli);
    cmd.args(["auth", "session", "issue"]);
    for s in SCOPES {
        cmd.args(["--scope", s]);
    }
    cmd.args(["--ttl", TTL, "--label", LABEL, "--token-only", "--log-level", "error"]);
    cmd.stdin(std::process::Stdio::null());
    let out = cmd.output().map_err(|e| format!("running {}: {e}", cli.display()))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.trim();
        return Err(format!(
            "`t3 auth session issue` failed ({}){}",
            out.status,
            if err.is_empty() { String::new() } else { format!(": {err}") }
        ));
    }
    let tok =
        String::from_utf8_lossy(&out.stdout).lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("").to_string();
    if tok.is_empty() || tok.contains(char::is_whitespace) {
        return Err("`t3 auth session issue` printed no token".into());
    }
    Ok(tok)
}

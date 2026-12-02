//! Chunk 09 spike: a **read-only** probe of T3's terminal RPC (`/ws`, Effect RPC, JSON framing).
//!
//! What it does, in order:
//! 1. `GET /api/auth/session` with the bearer token: prints whether the server accepts it and
//!    which scopes it carries (never the token).
//! 2. `POST /api/auth/websocket-ticket/rpc` (falls back to the unscoped route on 404): mints a
//!    short-lived WebSocket ticket. With t3code-nvim's MCP OAuth token this is refused (401); see
//!    `docs/t3rpc-findings.md`.
//! 3. Opens `ws://<host>/ws?orchestrationProtocol=2&wsTicket=…`, sends a `Ping`, then
//!    `subscribeTerminalMetadata` (scope `terminal:read`): the terminal *list*.
//! 4. Optionally (`--observe <threadId> <terminalId>`) `terminal.observe` (also `terminal:read`)
//!    on one existing terminal: prints the snapshot's metadata and the history *length* only.
//! 5. Interrupts both streams and closes.
//!
//! It never sends `terminal.open|attach|write|resize|clear|close` or anything else that changes
//! state. Every chunk is acknowledged (`Ack`), as the server's output window requires.
//!
//! Usage:
//! ```text
//! cargo run -p t3code-nvim-term --example t3rpc_probe -- [--origin http://127.0.0.1:3773]
//!     [--token-file ~/.config/t3code-nvim/token] [--observe <threadId> <terminalId>] [--secs 5]
//! ```
//! `--origin` defaults to `~/.t3/userdata/server-runtime.json`. Only `http://` origins are
//! supported (no TLS in this spike).

use std::io::ErrorKind;
use std::net::TcpStream;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tungstenite::{client::IntoClientRequest, Message, WebSocket};

type R<T> = Result<T, String>;

struct Args {
    origin: String,
    token_file: String,
    observe: Option<(String, String)>,
    secs: u64,
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

fn parse_args() -> R<Args> {
    let mut a = Args {
        origin: String::new(),
        token_file: format!("{}/.config/t3code-nvim/token", home()),
        observe: None,
        secs: 5,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--origin" => a.origin = it.next().ok_or("--origin needs a value")?,
            "--token-file" => a.token_file = it.next().ok_or("--token-file needs a value")?,
            "--secs" => a.secs = it.next().and_then(|s| s.parse().ok()).ok_or("--secs needs a number")?,
            "--observe" => {
                let t = it.next().ok_or("--observe needs <threadId> <terminalId>")?;
                let id = it.next().ok_or("--observe needs <threadId> <terminalId>")?;
                a.observe = Some((t, id));
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if a.origin.is_empty() {
        let p = format!("{}/.t3/userdata/server-runtime.json", home());
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).map_err(|e| format!("{p}: {e}"))?)
            .map_err(|e| format!("{p}: {e}"))?;
        a.origin = v["origin"].as_str().ok_or("server-runtime.json has no origin")?.to_string();
    }
    a.origin = a.origin.trim_end_matches('/').to_string();
    Ok(a)
}

/// The body of an HTTP reply, whatever its status, as (status, json-or-text).
fn http(req: ureq::Request, body: Option<&str>) -> R<(u16, Value)> {
    let res = match body {
        Some(b) => req.set("content-type", "application/json").send_string(b),
        None => req.call(),
    };
    let resp = match res {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(e) => return Err(format!("http: {e}")),
    };
    let status = resp.status();
    let text = resp.into_string().map_err(|e| format!("http body: {e}"))?;
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::String(text))))
}

/// Prints a JSON value with any `ticket`/`token`/`credential` string replaced.
fn redacted(v: &Value) -> String {
    fn walk(v: &Value) -> Value {
        match v {
            Value::Object(m) => Value::Object(
                m.iter()
                    .map(|(k, v)| {
                        let secret = matches!(k.as_str(), "ticket" | "token" | "credential" | "access_token");
                        (k.clone(), if secret && v.is_string() { json!("<redacted>") } else { walk(v) })
                    })
                    .collect(),
            ),
            Value::Array(a) => Value::Array(a.iter().map(walk).collect()),
            other => other.clone(),
        }
    }
    walk(v).to_string()
}

fn ticket(a: &Args, token: &str) -> R<String> {
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(10)).build();
    let auth = format!("Bearer {token}");

    let (st, session) = http(agent.get(&format!("{}/api/auth/session", a.origin)).set("authorization", &auth), None)?;
    println!(
        "GET /api/auth/session [{st}] authenticated={} scopes={} permissions={} sessionMethod={}",
        session["authenticated"], session["scopes"], session["permissions"], session["sessionMethod"]
    );

    for path in ["/api/auth/websocket-ticket/rpc", "/api/auth/websocket-ticket"] {
        let (st, v) = http(agent.post(&format!("{}{path}", a.origin)).set("authorization", &auth), None)?;
        println!("POST {path} [{st}] {}", redacted(&v));
        match st {
            200 => return v["ticket"].as_str().map(str::to_string).ok_or_else(|| "no ticket in reply".into()),
            404 => continue,
            _ => break,
        }
    }
    Err("no websocket ticket: this token is not a standard client session (see docs/t3rpc-findings.md)".into())
}

struct Rpc {
    ws: WebSocket<TcpStream>,
    log_frames: bool,
}

impl Rpc {
    fn connect(origin: &str, ticket: &str) -> R<Self> {
        let host = origin.strip_prefix("http://").ok_or("only http:// origins are supported")?;
        let url = format!(
            "ws://{host}/ws?orchestrationProtocol=2&wsTicket={ticket}&clientSurface=cli&clientDeviceType=desktop&clientOs=linux"
        );
        let stream = TcpStream::connect(host).map_err(|e| format!("connect {host}: {e}"))?;
        let req = url.into_client_request().map_err(|e| format!("ws request: {e}"))?;
        let (ws, resp) = tungstenite::client(req, stream).map_err(|e| match e {
            tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r)) => {
                let body = r.body().as_ref().map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default();
                format!("ws handshake: HTTP {} {body}", r.status())
            }
            other => format!("ws handshake: {other}"),
        })?;
        println!("WS /ws upgraded [{}]", resp.status());
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(250))).map_err(|e| e.to_string())?;
        Ok(Self { ws, log_frames: true })
    }

    fn send(&mut self, v: Value) -> R<()> {
        println!(">> {v}");
        self.ws.send(Message::text(v.to_string())).map_err(|e| format!("ws send: {e}"))
    }

    /// One decoded server message batch, or `None` on timeout. JSON serialization: a frame is
    /// one message object or an array of them.
    fn recv(&mut self) -> R<Option<Vec<Value>>> {
        match self.ws.read() {
            Ok(Message::Text(t)) => {
                let v: Value = serde_json::from_str(t.as_str()).map_err(|e| format!("bad frame: {e}"))?;
                Ok(Some(match v {
                    Value::Array(a) => a,
                    one => vec![one],
                }))
            }
            Ok(Message::Close(c)) => Err(format!("server closed: {c:?}")),
            Ok(_) => Ok(Some(vec![])),
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                Ok(None)
            }
            Err(e) => Err(format!("ws read: {e}")),
        }
    }
}

/// A terminal summary or snapshot without its history: ids, status, cwd, label, pid, size.
fn describe(t: &Value) -> String {
    let hist = t.get("history").and_then(Value::as_str).map(|h| format!(" history={}B", h.len())).unwrap_or_default();
    format!(
        "thread={} terminal={} status={} cwd={} worktree={} label={:?} pid={} running_sub={} size={}x{} updated={}{hist}",
        t["threadId"], t["terminalId"], t["status"], t["cwd"], t["worktreePath"],
        t["label"].as_str().unwrap_or(""), t["pid"], t["hasRunningSubprocess"], t["cols"], t["rows"], t["updatedAt"]
    )
}

fn on_chunk_value(req: &str, v: &Value) {
    match (req, v["type"].as_str()) {
        ("1", Some("snapshot")) => {
            let ts = v["terminals"].as_array().cloned().unwrap_or_default();
            println!("   terminal list snapshot: {} terminal(s), managerId={}", ts.len(), v["managerId"]);
            for t in &ts {
                println!("   - {}", describe(t));
            }
        }
        ("1", Some("upsert")) => println!("   upsert {}", describe(&v["terminal"])),
        ("1", Some("remove")) => println!("   remove thread={} terminal={}", v["threadId"], v["terminalId"]),
        (_, Some("snapshot" | "started" | "restarted")) => println!("   {} {}", v["type"], describe(&v["snapshot"])),
        (_, Some("output")) => println!("   output {}B (not shown)", v["data"].as_str().map_or(0, str::len)),
        (_, Some(other)) => println!("   {other} {}", redacted(v)),
        _ => println!("   ? {}", redacted(v)),
    }
}

fn run(a: &Args) -> R<()> {
    let token = std::fs::read_to_string(&a.token_file).map_err(|e| format!("{}: {e}", a.token_file))?;
    let ticket = ticket(a, token.trim())?;
    let mut rpc = Rpc::connect(&a.origin, &ticket)?;

    rpc.send(json!({"_tag": "Ping"}))?;
    rpc.send(json!({"_tag": "Request", "id": "1", "tag": "subscribeTerminalMetadata", "payload": {}, "headers": []}))?;
    let mut observing = false;
    let deadline = Instant::now() + Duration::from_secs(a.secs);
    while Instant::now() < deadline {
        let Some(batch) = rpc.recv()? else { continue };
        for m in batch {
            let tag = m["_tag"].as_str().unwrap_or("");
            match tag {
                "Pong" => println!("<< Pong"),
                "Chunk" => {
                    let rid = m["requestId"].as_str().unwrap_or("").to_string();
                    let n = m["values"].as_array().map_or(0, Vec::len);
                    println!("<< Chunk requestId={rid} values={n}");
                    for v in m["values"].as_array().into_iter().flatten() {
                        on_chunk_value(&rid, v);
                    }
                    // The output window holds back further chunks until this is acknowledged.
                    rpc.send(json!({"_tag": "Ack", "requestId": rid}))?;
                    if rid == "1" && !observing {
                        if let Some((thread, term)) = &a.observe {
                            observing = true;
                            rpc.send(json!({"_tag": "Request", "id": "2", "tag": "terminal.observe",
                                "payload": {"threadId": thread, "terminalId": term, "supportsSnapshotSequenceState": false},
                                "headers": []}))?;
                        }
                    }
                }
                "Exit" => println!("<< Exit requestId={} exit={}", m["requestId"], redacted(&m["exit"])),
                _ if rpc.log_frames => println!("<< {}", redacted(&m)),
                _ => {}
            }
        }
    }
    rpc.send(json!({"_tag": "Interrupt", "requestId": "1", "interruptors": []}))?;
    if observing {
        rpc.send(json!({"_tag": "Interrupt", "requestId": "2", "interruptors": []}))?;
    }
    // Drain the Exit replies to the interrupts briefly, then close.
    let end = Instant::now() + Duration::from_millis(750);
    while Instant::now() < end {
        if let Some(batch) = rpc.recv()? {
            for m in batch {
                if m["_tag"] == "Exit" {
                    println!("<< Exit requestId={} exit={}", m["requestId"], redacted(&m["exit"]));
                }
            }
        }
    }
    let _ = rpc.ws.close(None);
    let _ = rpc.ws.flush();
    println!("closed");
    Ok(())
}

fn main() {
    let code = match parse_args().and_then(|a| run(&a)) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("t3rpc_probe: {e}");
            2
        }
    };
    std::process::exit(code);
}

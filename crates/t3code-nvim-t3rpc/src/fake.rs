//! An in-process fake T3 for the tests: the ticket route and `/ws` on one port, the RPC
//! answered by a closure.
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use tungstenite::Message;

/// What a request is answered with: the messages to send back (an `Exit` among them, or not).
pub type Handler = Box<dyn Fn(&str, &Value) -> Vec<Value> + Send + Sync>;

pub struct Fake {
    pub origin: String,
    /// `(tag, payload)` of every request received.
    pub requests: Arc<Mutex<Vec<(String, Value)>>>,
    /// Every other message received (`Ack`s).
    pub others: Arc<Mutex<Vec<Value>>>,
}

/// The token the fake accepts.
pub const GOOD: &str = "good-token";

impl Fake {
    pub fn start(handler: Handler) -> Fake {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", l.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(vec![]));
        let others = Arc::new(Mutex::new(vec![]));
        let handler = Arc::new(handler);
        let (r, o) = (requests.clone(), others.clone());
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let (r, o, h) = (r.clone(), o.clone(), handler.clone());
                std::thread::spawn(move || serve(s, &r, &o, &h));
            }
        });
        Fake { origin, requests, others }
    }
}

fn serve(mut s: TcpStream, reqs: &Mutex<Vec<(String, Value)>>, others: &Mutex<Vec<Value>>, h: &Handler) {
    let mut first = [0u8; 4];
    if s.peek(&mut first).is_err() {
        return;
    }
    if &first == b"POST" {
        // read the head (the ticket route has no body)
        let mut head = vec![];
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && s.read(&mut b).unwrap_or(0) == 1 {
            head.push(b[0]);
        }
        let head = String::from_utf8_lossy(&head).to_lowercase();
        let ok = head.contains(&format!("authorization: bearer {}", GOOD.to_lowercase()));
        let (status, body) = if ok {
            ("200 OK", json!({"ticket": "tkt", "expiresAt": "x"}).to_string())
        } else {
            ("401 Unauthorized", "{}".to_string())
        };
        let _ = write!(s, "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        return;
    }
    let mut ticket_ok = false;
    let ws = tungstenite::accept_hdr(s, |req: &tungstenite::handshake::server::Request, resp| {
        let q = req.uri().query().unwrap_or("");
        ticket_ok = q.contains("wsTicket=tkt") && q.contains("orchestrationProtocol=2");
        Ok(resp)
    });
    let Ok(mut ws) = ws else { return };
    if !ticket_ok {
        let _ = ws.close(None);
        return;
    }
    while let Ok(m) = ws.read() {
        let Message::Text(t) = m else { continue };
        let v: Value = serde_json::from_str(t.as_str()).unwrap();
        if v["_tag"] == "Request" {
            let tag = v["tag"].as_str().unwrap_or("").to_string();
            reqs.lock().unwrap().push((tag.clone(), v["payload"].clone()));
            for out in h(&tag, &v["payload"]) {
                if ws.send(Message::text(out.to_string())).is_err() {
                    return;
                }
            }
        } else {
            others.lock().unwrap().push(v);
        }
    }
}

pub fn success(value: Value) -> Value {
    json!({"_tag": "Exit", "requestId": "1", "exit": {"_tag": "Success", "value": value}})
}

pub fn fail(error: Value) -> Value {
    json!({"_tag": "Exit", "requestId": "1", "exit": {"_tag": "Failure", "cause": [{"_tag": "Fail", "error": error}]}})
}

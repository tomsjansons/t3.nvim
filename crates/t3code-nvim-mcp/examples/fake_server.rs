//! A standalone fake T3 server for end-to-end tests of other processes (the Neovim client
//! against a real `t3code-nvim serve`): [`t3code_nvim_mcp::fake::FakeMcp`] with its tools answered from a
//! world file.
//!
//! ```text
//! cargo run -p t3code-nvim-mcp --example fake_server --features fake -- --token TOK --world world.json [--log calls.jsonl]
//! ```
//!
//! It prints its origin (`http://127.0.0.1:<port>`) on the first line of stdout and serves until
//! killed or until its stdin closes. The world file is read again on every call, so a test can
//! change it while the daemon runs:
//!
//! ```json
//! {"env": "L", "threads": [{"threadId": "t1", "title": "…", "status": "completed", …}],
//!  "items": {"t1": [{"itemId": "a", "position": 0, "type": "user_message", "status": "completed", "text": "hi"}]}}
//! ```
//!
//! Only reads are answered from the world. Sends, `t3_thread_organize`, `t3_thread_interrupt`, `t3_thread_update`
//! and `t3_thread_launch` (which answers `threadId: "t-new"`) are acknowledged without changing
//! it, and with `--log` each is appended to that file as a `{"tool", "args"}` JSON line. Every
//! other state-changing tool fails.
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::PathBuf;
use t3code_nvim_mcp::fake::{FakeMcp, ToolReply};
use t3code_nvim_model::{obj, Get, Obj};

fn world(path: &PathBuf) -> Obj {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    obj(serde_json::from_str::<Value>(&text).unwrap_or_else(|_| json!({})))
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut token, mut path, mut log) = ("tok".to_string(), None, None::<PathBuf>);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--token" => token = args.next().expect("--token TOKEN"),
            "--world" => path = Some(PathBuf::from(args.next().expect("--world FILE"))),
            "--log" => log = Some(PathBuf::from(args.next().expect("--log FILE"))),
            other => panic!("unknown argument {other:?}"),
        }
    }
    let path = path.expect("--world FILE");
    let fake = FakeMcp::start(&token);

    let p = path.clone();
    fake.on("t3_environment_links", move |_| {
        let w = world(&p);
        ToolReply::Ok(json!({"environmentId": w.s("env").unwrap_or("L"), "links": []}))
    });
    fake.reply(
        "t3_project_list",
        json!({"projects": [{"id": "p1", "title": "proj", "workspaceRoot": "/w"}], "nextCursor": null}),
    );
    let p = path.clone();
    fake.on("t3_thread_list", move |args| {
        let w = world(&p);
        let active_only = args.get("settled") == Some(&json!(false));
        let rows: Vec<Value> = w.arr("threads").into_iter().filter(|r| !(active_only && r.b("settled"))).collect();
        ToolReply::Ok(json!({"threads": rows}))
    });
    let p = path.clone();
    fake.on("t3_thread_read", move |args| {
        let w = world(&p);
        let tid = args.st("threadId");
        let Some(thread) = w.arr("threads").into_iter().find(|r| r.st("threadId") == tid) else {
            return ToolReply::ToolError(format!("Thread '{tid}' was not found."));
        };
        let mut thread = obj(thread);
        let items = w.get("items").and_then(|i| i.get(tid)).and_then(|v| v.as_array().cloned()).unwrap_or_default();
        thread.insert("itemCount".into(), (items.len() as i64).into());
        let after = args.i("afterPosition");
        let limit = args.i("limit").max(0) as usize;
        let newer: Vec<&Value> = items.iter().filter(|i| i.i("position") > after).collect();
        let page: Vec<Value> = newer.iter().take(limit).map(|v| (*v).clone()).collect();
        ToolReply::Ok(json!({"thread": thread, "items": page, "hasMore": newer.len() > page.len()}))
    });
    for tool in [
        "t3_thread_send",
        "t3_thread_send_attachments",
        "t3_thread_organize",
        "t3_thread_interrupt",
        "t3_thread_launch",
        "t3_thread_update",
    ] {
        let log = log.clone();
        fake.on(tool, move |args| {
            if let Some(l) = &log {
                let line = json!({"tool": tool, "args": Value::Object(args.clone())}).to_string() + "\n";
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(l) {
                    let _ = f.write_all(line.as_bytes());
                }
            }
            if tool == "t3_thread_launch" {
                ToolReply::Ok(json!({"threadId": "t-new"}))
            } else {
                ToolReply::Ok(json!({"ok": true}))
            }
        });
    }

    println!("{}", fake.origin());
    std::io::stdout().flush().ok();
    // serve until stdin closes (the test went away) or we are killed
    let mut sink = [0u8; 64];
    while std::io::stdin().read(&mut sink).is_ok_and(|n| n > 0) {}
}

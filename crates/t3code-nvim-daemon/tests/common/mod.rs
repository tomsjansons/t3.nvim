//! Shared end-to-end fixtures: a fake T3 (FakeMcp with a tiny world model behind its tools),
//! temp dirs for every path the daemon touches, and wait-for helpers.
//!
//! Also used by the `t3code-nvim` binary's tests (`#[path]`-included), so it only depends on crates
//! both have.
#![allow(dead_code)]
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use t3code_nvim_mcp::fake::{FakeMcp, ToolReply};
use t3code_nvim_model::{obj, Get, Obj};

/// The fake's local environment id.
pub const ENV: &str = "L";
/// The token the fake accepts.
pub const TOKEN: &str = "tok-e2e";

/// What the fake T3 knows.
#[derive(Default, Debug)]
pub struct World {
    /// Rows of the local machine.
    pub threads: Vec<Obj>,
    /// Thread id → transcript items.
    pub items: HashMap<String, Vec<Value>>,
    /// Messages sent (`t3_thread_send` / `t3_thread_send_attachments` / `t3_thread_launch` args).
    pub sent: Vec<(String, Obj)>,
    /// Reads take this long (a slow server).
    pub read_delay: Option<Duration>,
    /// Sends take this long.
    pub send_delay: Option<Duration>,
}

impl World {
    /// Set a thread's status (and run id), bumping `updatedAt`.
    pub fn set_status(&mut self, tid: &str, status: &str, run: &str) {
        let now = chrono::Utc::now().to_rfc3339();
        if let Some(r) = self.threads.iter_mut().find(|r| r.st("threadId") == tid) {
            r.insert("status".into(), status.into());
            r.insert("latestRunId".into(), run.into());
            r.insert("updatedAt".into(), now.into());
        }
    }

    /// Append an item to a thread.
    pub fn push_item(&mut self, tid: &str, typ: &str, text: &str) {
        let v = self.items.entry(tid.to_string()).or_default();
        let pos = v.len() as i64;
        v.push(item(&format!("{tid}-{pos}"), pos, typ, text));
        let now = chrono::Utc::now().to_rfc3339();
        if let Some(r) = self.threads.iter_mut().find(|r| r.st("threadId") == tid) {
            r.insert("updatedAt".into(), now.into());
            r.insert("itemCount".into(), (pos + 1).into());
        }
    }
}

/// A thread row as `t3_thread_list` returns it.
pub fn row(tid: &str, status: &str, run: &str) -> Obj {
    obj(json!({"threadId": tid, "title": format!("title {tid}"), "status": status, "latestRunId": run,
               "updatedAt": chrono::Utc::now().to_rfc3339(), "pendingBackgroundTasks": false,
               "projectId": "p1", "itemCount": 0}))
}

/// A finished transcript item.
pub fn item(id: &str, pos: i64, typ: &str, text: &str) -> Value {
    json!({"itemId": id, "position": pos, "type": typ, "status": "completed", "text": text})
}

fn lock(w: &Mutex<World>) -> std::sync::MutexGuard<'_, World> {
    w.lock().unwrap_or_else(|p| p.into_inner())
}

/// Answer the tools the daemon uses from `world`.
pub fn install(fake: &FakeMcp, world: Arc<Mutex<World>>) {
    fake.reply("t3_environment_links", json!({"environmentId": ENV, "links": []}));
    fake.reply(
        "t3_project_list",
        json!({"projects": [{"id": "p1", "title": "proj", "workspaceRoot": "/w"}], "nextCursor": null}),
    );
    let w = world.clone();
    fake.on("t3_thread_list", move |args| {
        let w = lock(&w);
        let active_only = args.get("settled") == Some(&json!(false));
        let rows: Vec<Obj> = w.threads.iter().filter(|r| !(active_only && r.b("settled"))).cloned().collect();
        ToolReply::Ok(json!({"threads": rows}))
    });
    let w = world.clone();
    fake.on("t3_thread_read", move |args| {
        let delay = lock(&w).read_delay;
        if let Some(d) = delay {
            std::thread::sleep(d);
        }
        let w = lock(&w);
        let tid = args.st("threadId");
        let Some(mut thread) = w.threads.iter().find(|r| r.st("threadId") == tid).cloned() else {
            return ToolReply::ToolError(format!("Thread '{tid}' was not found."));
        };
        let items = w.items.get(tid).cloned().unwrap_or_default();
        thread.insert("itemCount".into(), (items.len() as i64).into());
        let after = args.i("afterPosition");
        let limit = args.i("limit").max(0) as usize;
        let page: Vec<Value> = items.iter().filter(|i| i.i("position") > after).take(limit).cloned().collect();
        let more = items.iter().filter(|i| i.i("position") > after).count() > page.len();
        ToolReply::Ok(json!({"thread": thread, "items": page, "hasMore": more}))
    });
    let w = world.clone();
    fake.on("t3_thread_launch", move |args| {
        lock(&w).sent.push(("t3_thread_launch".to_string(), args.clone()));
        ToolReply::Ok(json!({"threadId": "t-new"}))
    });
    for tool in ["t3_thread_send", "t3_thread_send_attachments"] {
        let w = world.clone();
        fake.on(tool, move |args| {
            let delay = lock(&w).send_delay;
            if let Some(d) = delay {
                std::thread::sleep(d);
            }
            lock(&w).sent.push((tool.to_string(), args.clone()));
            ToolReply::Ok(json!({"ok": true}))
        });
    }
    fake.on("t3_attachment_prepare_upload", |args| {
        let name = args.get("upload").map(|u| u.st("name").to_string()).unwrap_or_default();
        ToolReply::Ok(json!({"attachmentId": format!("att-{name}"), "relativeUrl": format!("/attachments/upload/{name}")}))
    });
}

/// Temp dirs, a fake T3 and its world.
pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub fake: FakeMcp,
    pub world: Arc<Mutex<World>>,
}

impl Fixture {
    /// A fake T3 with these local threads, and a token file it accepts.
    pub fn new(threads: Vec<Obj>) -> Fixture {
        let dir = tempfile::Builder::new().prefix("t3code-nvim-e2e").tempdir_in(short_tmp()).unwrap();
        let fake = FakeMcp::start(TOKEN);
        let world = Arc::new(Mutex::new(World { threads, ..Default::default() }));
        install(&fake, world.clone());
        std::fs::write(dir.path().join("token"), format!("{TOKEN}\n")).unwrap();
        Fixture { dir, fake, world }
    }

    /// Change the world.
    pub fn world<R>(&self, f: impl FnOnce(&mut World) -> R) -> R {
        f(&mut self.world.lock().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }

    /// The socket.
    pub fn socket(&self) -> PathBuf {
        self.path("sock")
    }

    /// The cache dir.
    pub fn cache(&self) -> PathBuf {
        self.path("cache")
    }

    /// `T3CODE_NVIM_*` overrides pointing a `t3code-nvim` process at this fixture.
    pub fn env(&self) -> Vec<(String, String)> {
        let p = |s: &str| self.path(s).to_string_lossy().into_owned();
        vec![
            ("T3CODE_NVIM_SOCKET".into(), p("sock")),
            ("T3CODE_NVIM_SERVER_URL".into(), self.fake.origin()),
            ("T3CODE_NVIM_TOKEN_FILE".into(), p("token")),
            ("T3CODE_NVIM_CACHE_DIR".into(), p("cache")),
            ("T3CODE_NVIM_T3_SETTINGS".into(), p("settings.json")),
            ("T3CODE_NVIM_HOSTS_FILE".into(), p("hosts.json")),
            ("T3CODE_NVIM_SPOOL_DIR".into(), p("spool")),
            ("T3CODE_NVIM_CONFIG".into(), p("t3code-nvim.toml")),
            ("T3CODE_NVIM_PERSIST_SECS".into(), "0.2".into()),
            ("T3CODE_NVIM_IDLE_EXIT_SECS".into(), "60".into()),
            ("T3CODE_NVIM_TEST".into(), "1".into()),
        ]
    }
}

/// A short temp root: Unix socket paths are limited to ~108 bytes.
pub fn short_tmp() -> PathBuf {
    let p = PathBuf::from("/tmp");
    if p.is_dir() {
        p
    } else {
        std::env::temp_dir()
    }
}

/// Wait until `f` is true (polling every 20 ms), up to `secs`.
pub fn wait_for(secs: f64, what: &str, mut f: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < until {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

/// A file's text, or "".
pub fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

/// The `params` of a notification frame, with its method.
pub fn note(f: &t3code_nvim_proto::Frame) -> Option<(&str, &Value)> {
    match f {
        t3code_nvim_proto::Frame::Notification { method, params: Some(p) } => Some((method.as_str(), p)),
        _ => None,
    }
}

/// The text of every `append` for `key` among frames.
pub fn appended(frames: &[t3code_nvim_proto::Frame], key: &str) -> Vec<String> {
    frames
        .iter()
        .filter_map(note)
        .filter(|(m, p)| *m == "append" && p.st("key") == key)
        .flat_map(|(_, p)| p.arr("lines").into_iter().filter_map(|l| l.as_str().map(String::from)).collect::<Vec<_>>())
        .collect()
}

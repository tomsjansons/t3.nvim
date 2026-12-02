//! The follower fed arbitrary read sequences: no item is shown as final twice, and the cursor
//! never moves past an item the poll last saw unfinished or back without one to re-read, and
//! results of stale requests are ignored (`t3code_nvim_follow::check`).
//!
//! Each step takes bytes: a tag (fail / page / reset / new poll), then for a page a few items
//! of (id, position, type, final) and the thread's status and run.
#![no_main]
use libfuzzer_sys::fuzz_target;
use serde_json::{json, Value};
use t3code_nvim_follow::check::Checked;
use t3code_nvim_follow::{Config, Follower, Next, ReadError};
use t3code_nvim_model::{obj, Env};

const TYPES: [&str; 4] = ["assistant_message", "user_input_request", "command", "secret_request"];
const STATUS: [&str; 6] = ["running", "completed", "failed", "idle", "waiting", "queued"];

fuzz_target!(|data: &[u8]| {
    let mut b = data.iter().copied();
    let history = b.next().unwrap_or(0) as i64 % 40;
    let local = b.next().unwrap_or(0) % 2 == 0;
    let env = Env { id: "e".into(), label: "e".into(), local };
    let mut c = Checked::new(Follower::new(Config { env, history }));
    let now = "2026-11-29T12:00:00Z".parse().unwrap();
    let mut req = c.start_poll();
    // a request kept back, to deliver its result late
    let mut held = None;
    while let Some(tag) = b.next() {
        let res = match tag % 8 {
            0 => Err(if tag & 16 == 0 { ReadError::Rejected } else { ReadError::Transient }),
            1 => {
                held = Some(req);
                req = c.reset();
                continue;
            }
            2 => {
                held = Some(req);
                req = c.start_poll();
                continue;
            }
            _ => {
                let n = b.next().unwrap_or(0) % 8;
                let mut items = vec![];
                for _ in 0..n {
                    let (id, pos, kind) =
                        (b.next().unwrap_or(0) % 16, b.next().unwrap_or(0) % 64, b.next().unwrap_or(0));
                    let status = if kind & 1 == 0 { "completed" } else { "streaming" };
                    items.push(json!({"itemId": format!("i{id}"), "position": pos, "type": TYPES[(kind >> 1) as usize % 4], "status": status}));
                }
                let st = b.next().unwrap_or(0);
                let thread = json!({"status": STATUS[st as usize % 6], "latestRunId": format!("r{}", st / 6 % 4),
                                    "settled": st % 7 == 0, "itemCount": st % 50});
                Ok(obj(json!({"items": Value::Array(items), "thread": thread, "hasMore": tag & 8 != 0})))
            }
        };
        // now and then, the result of a stale request (it must be ignored)
        let target = match held.take() {
            Some(old) if tag & 32 != 0 => old,
            _ => req,
        };
        let step = c.feed(target, res.as_ref().map_err(|e| *e), now).unwrap_or_else(|v| panic!("{v:?}"));
        if target != req {
            assert_eq!(step.next, Next::Stale);
            continue;
        }
        req = match step.next {
            Next::Read(r) => r,
            _ => c.start_poll(),
        };
    }
});

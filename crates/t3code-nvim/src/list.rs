//! `t3code-nvim list`: every machine's threads and their state, straight from T3 (no daemon needed).
use crate::api::*;
use crate::util::*;
use serde_json::json;

/// Waiting / limited for rows on older servers, read from each thread's latest activity with
/// up to 4 clients in parallel (as the board did).
fn add_tails(env: &Env, rows: &mut [Obj]) {
    let todo: Vec<usize> = (0..rows.len()).filter(|&i| needs_tail(&rows[i])).collect();
    if !todo.is_empty() {
        let pool: Vec<T3> = (0..4.min(todo.len())).filter_map(|_| T3::new().ok()).collect();
        if !pool.is_empty() {
            let eid = if env.local { None } else { Some(env.id.clone()) };
            let n = pool.len();
            let jobs: Vec<(usize, String, i64, Option<String>)> = todo
                .iter()
                .map(|&i| {
                    let r = &rows[i];
                    (i, r.st("threadId").to_string(), r.i("itemCount"), r.s("latestRunId").map(String::from))
                })
                .collect();
            let results: Vec<(usize, Option<t3code_nvim_model::Tail>)> = std::thread::scope(|s| {
                let handles: Vec<_> = (0..n)
                    .map(|k| {
                        let (pool, jobs, eid) = (&pool, &jobs, &eid);
                        s.spawn(move || {
                            let mut out = vec![];
                            for (j, (i, tid, count, run)) in jobs.iter().enumerate() {
                                if j % n != k {
                                    continue;
                                }
                                let tail = pool[k]
                                    .tool(
                                        "t3_thread_read",
                                        json!({"environmentId": eid, "threadId": tid, "view": "activity",
                                               "afterPosition": (count - 25).max(0), "limit": 25, "maxCharsPerItem": 400}),
                                    )
                                    .ok()
                                    .and_then(|d| tail_state(&d.arr("items"), run.as_deref()));
                                out.push((*i, tail));
                            }
                            out
                        })
                    })
                    .collect();
                handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
            });
            for (i, tail) in results {
                set_tail(&mut rows[i], tail);
            }
        }
    }
    for r in rows.iter_mut() {
        set_state(r);
    }
}

pub fn cmd_list(all: bool) -> R<()> {
    let api = T3::new()?;
    let (_, envs) = api.environments()?;
    for env in &envs {
        let eid = if env.local { None } else { Some(env.id.as_str()) };
        let mut threads: Vec<Obj> = match api.threads(eid, if all { None } else { Some(false) }, 100, None) {
            Ok(t) => t.iter().map(|t| norm(t, env)).collect(),
            Err(e) => {
                println!("{}", c("38;5;160", &format!("✗ {}: {e}", env.label)));
                continue;
            }
        };
        add_tails(env, &mut threads);
        for t in threads {
            if t.st("relationshipToParent") == "subagent" && !all {
                continue;
            }
            let s = style(t.st("state"));
            println!(
                "{} {:<9} {:>4}  {:<14} {}",
                c(s.col, s.glyph),
                s.label,
                ago(t.s("updatedAt")),
                take(&env.label, 14),
                one_line(t.st("title"), 60)
            );
        }
    }
    Ok(())
}

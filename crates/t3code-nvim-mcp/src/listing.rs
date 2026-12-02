//! Reading environments, projects and threads, over any [`T3Api`].
use crate::client::T3;
use crate::error::{T3Error, R};
use crate::paths::hostname;
use crate::{T3Api, DEFAULT_TIMEOUT};
use serde_json::{json, Value};
use t3code_nvim_model::text::take;
use t3code_nvim_model::{obj, Env, Get, Obj};

/// Newest threads per project fetched from an older linked server.
pub const LEGACY_PER_PROJECT: i64 = 30;

/// A thread list, and how it was read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThreadList {
    /// The rows, newest first.
    pub threads: Vec<Obj>,
    /// The server is older: read project by project.
    pub legacy: bool,
    /// Threads that couldn't be read through the link (only when `legacy`).
    pub skipped: i64,
}

/// Helpers over [`T3Api`]; implemented for every `T3Api`, `dyn T3Api` included.
pub trait T3ApiExt: T3Api {
    /// [`T3Api::call`] with the default 60 s timeout.
    fn tool(&self, tool: &str, args: Value) -> R<Obj> {
        self.call(tool, args, DEFAULT_TIMEOUT)
    }

    /// (local environment id, [this machine, linked machines...]).
    fn environments(&self) -> R<(String, Vec<Env>)> {
        let d = self.tool("t3_environment_links", json!({}))?;
        let local = d.st("environmentId").to_string();
        let mut envs = vec![Env { id: local.clone(), label: hostname(), local: true }];
        for l in d.arr("links") {
            let id = l.st("environmentId").to_string();
            let label = l.s("label").map(String::from).unwrap_or_else(|| take(&id, 8));
            envs.push(Env { id, label, local: false });
        }
        Ok((local, envs))
    }

    /// A machine's projects, every page, archived and deleted ones left out.
    fn projects(&self, env: Option<&str>) -> R<Vec<Obj>> {
        let mut out: Vec<Obj> = vec![];
        let mut cursor = Value::from(0);
        while !cursor.is_null() {
            let d = self.tool("t3_project_list", json!({"environmentId": env, "cursor": cursor, "limit": 100}))?;
            out.extend(d.arr("projects").into_iter().map(obj));
            cursor = d.get("nextCursor").cloned().unwrap_or(Value::Null);
        }
        Ok(out.into_iter().filter(|p| !p.b("archivedAt") && !p.b("deletedAt")).collect())
    }

    /// Threads on one machine. `settled`: `Some(false)` = active only, `None` = all.
    /// `projects` are the project ids to page through on an older server (else all of them).
    ///
    /// An older linked server lacks `allProjects`, and the odd thread it returns doesn't decode
    /// here. Then this asks project by project, newest first, splitting any page that fails
    /// until the thread that breaks it is isolated and skipped.
    fn thread_list(
        &self,
        env: Option<&str>,
        settled: Option<bool>,
        limit: i64,
        projects: Option<Vec<String>>,
    ) -> R<ThreadList> {
        match self.tool(
            "t3_thread_list",
            json!({"environmentId": env, "allProjects": true, "settled": settled, "limit": limit}),
        ) {
            Ok(d) => {
                return Ok(ThreadList {
                    threads: d.arr("threads").into_iter().map(obj).collect(),
                    ..Default::default()
                })
            }
            Err(T3Error::VersionMismatch { .. }) => {}
            Err(e) => return Err(e),
        }
        let pids = match projects {
            Some(p) => p,
            None => self.projects(env)?.iter().map(|p| p.st("id").to_string()).collect(),
        };
        let mut skipped = 0;
        let mut out = vec![];
        for pid in pids {
            out.extend(legacy_page(self, env, settled, &pid, 0, LEGACY_PER_PROJECT, &mut skipped)?);
        }
        out.sort_by(|a, b| b.st("updatedAt").cmp(a.st("updatedAt")));
        out.truncate(limit.max(0) as usize);
        Ok(ThreadList { threads: out, legacy: true, skipped })
    }
}

impl<T: T3Api + ?Sized> T3ApiExt for T {}

fn legacy_page<A: T3Api + ?Sized>(
    api: &A,
    env: Option<&str>,
    settled: Option<bool>,
    pid: &str,
    cursor: i64,
    n: i64,
    skipped: &mut i64,
) -> R<Vec<Obj>> {
    match api.tool(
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
            if !matches!(e, T3Error::VersionMismatch { .. }) {
                return Err(e);
            }
            let h = n / 2;
            let mut a = legacy_page(api, env, settled, pid, cursor, h, skipped)?;
            a.extend(legacy_page(api, env, settled, pid, cursor + h, n - h, skipped)?);
            Ok(a)
        }
    }
}

impl T3 {
    /// [`T3ApiExt::thread_list`], remembering in [`T3::legacy`] and [`T3::skipped`] which
    /// environments run an older server and how many of their threads were unreadable.
    pub fn threads(
        &self,
        env: Option<&str>,
        settled: Option<bool>,
        limit: i64,
        projects: Option<Vec<String>>,
    ) -> R<Vec<Obj>> {
        let l = self.thread_list(env, settled, limit, projects)?;
        if let (Some(e), true) = (env, l.legacy) {
            self.legacy.lock().unwrap_or_else(|p| p.into_inner()).insert(e.to_string());
            self.skipped.lock().unwrap_or_else(|p| p.into_inner()).insert(e.to_string(), l.skipped);
        }
        Ok(l.threads)
    }
}

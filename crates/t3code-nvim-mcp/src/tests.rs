use crate::fake::*;
use crate::*;
use serde_json::{json, Value};
use std::time::Duration;
use t3code_nvim_model::Get;
use t3code_nvim_proto::ErrorKind;

const T: Duration = Duration::from_secs(10);

fn server() -> FakeMcp {
    FakeMcp::start("tok")
}

#[test]
fn call_returns_structured_content_and_drops_nulls() {
    let srv = server();
    srv.reply("t3_thread_read", json!({"items": [1, 2]}));
    let api = srv.client();
    let r = api.call("t3_thread_read", json!({"threadId": "t", "environmentId": null, "limit": 5}), T).unwrap();
    assert_eq!(Value::Object(r), json!({"items": [1, 2]}));
    let c = &srv.calls()[0];
    assert_eq!(Value::Object(c.args.clone()), json!({"threadId": "t", "limit": 5}));
    // empty or missing structuredContent reads as {}
    srv.reply("t3_thread_send", json!({}));
    assert!(api.tool("t3_thread_send", json!({})).unwrap().is_empty());
}

#[test]
fn sse_answers() {
    let srv = server();
    srv.with(|s| s.sse = true);
    srv.reply("t3_environment_links", json!({"environmentId": "e1", "links": [{"environmentId": "abcdef123456"}, {"environmentId": "e3", "label": "box"}]}));
    let (local, envs) = srv.client().environments().unwrap();
    assert_eq!(local, "e1");
    assert_eq!(envs.len(), 3);
    assert!(envs[0].local);
    assert_eq!((envs[1].label.as_str(), envs[1].local), ("abcdef12", false));
    assert_eq!(envs[2].label, "box");
}

#[test]
fn session_id_flow() {
    let srv = server();
    srv.reply("x", json!({"ok": 1}));
    let api = srv.client();
    api.tool("x", json!({})).unwrap();
    api.tool("x", json!({})).unwrap();
    assert_eq!(srv.with(|s| s.inits), 1, "one session for both calls");
    let calls = srv.calls();
    assert!(calls.iter().all(|c| c.session.as_deref() == Some("session-1")));
    // the server forgets the session: 404, then a new session and the call goes through
    srv.expire_sessions();
    api.tool("x", json!({})).unwrap();
    assert_eq!(srv.with(|s| s.inits), 2);
    assert_eq!(srv.calls().last().unwrap().session.as_deref(), Some("session-2"));
}

#[test]
fn unauthorized_is_need_login() {
    let srv = server();
    srv.reply("x", json!({}));
    let api = T3::connect(srv.url(), "wrong");
    let e = api.tool("x", json!({})).unwrap_err();
    assert!(matches!(e, T3Error::NeedLogin(_)), "{e:?}");
    assert_eq!(e.msg(), "T3 sign-in expired or revoked: run `t3code-nvim login`");
    assert_eq!(e.kind(), ErrorKind::NeedLogin);
    // no token at all: refused before any request
    let api = T3::connect(srv.url(), "");
    let e = api.tool("x", json!({})).unwrap_err();
    assert_eq!(e, T3Error::NeedLogin("not signed in: run `t3code-nvim login`".into()));
    assert_eq!(srv.with(|s| s.inits), 0);
    // 401 on a tool call itself (token revoked mid-session)
    let srv = server();
    srv.on("x", |_| ToolReply::Status(401));
    assert!(matches!(srv.client().tool("x", json!({})), Err(T3Error::NeedLogin(_))));
}

#[test]
fn tool_errors_are_typed() {
    let srv = server();
    srv.on("plain", |_| ToolReply::ToolError("thread not found".into()));
    srv.on("wrapped", |_| ToolReply::ToolError(r#"{"message": "inner text", "code": 3}"#.into()));
    srv.on("rpc", |_| ToolReply::RpcError("bad args".into()));
    srv.on("t3_thread_send", |_| {
        ToolReply::ToolError(
            "Thread t1 now runs in full-access/default mode, above what this caller may change.".into(),
        )
    });
    srv.on("t3_thread_organize", |_| {
        ToolReply::ToolError(r#"{"code": "capability_denied", "message": "Only a caller with full-access/default access can do that. This caller is limited to approval-required/default."}"#.into())
    });
    srv.on("t3_thread_list", |_| ToolReply::ToolError("rate limit exceeded".into()));
    srv.on("t3_thread_launch", |_| ToolReply::ToolError("project limit reached".into()));
    srv.on("old", |_| ToolReply::ToolError("Decoding failed: Expected X, the value did not match this version".into()));
    let api = srv.client();
    let e = api.tool("plain", json!({})).unwrap_err();
    assert_eq!(e, T3Error::Tool { tool: "plain".into(), message: "thread not found".into() });
    assert_eq!(e.to_string(), "thread not found");
    assert_eq!(api.tool("wrapped", json!({})).unwrap_err().msg(), "inner text");
    let e = api.tool("rpc", json!({})).unwrap_err();
    assert_eq!(e.msg(), "rpc: bad args");
    assert_eq!(e.tool(), Some("rpc"));
    let e = api.tool("t3_thread_send", json!({})).unwrap_err();
    assert!(matches!(e, T3Error::ModeDenied { .. }), "{e:?}");
    assert_eq!(e.kind(), ErrorKind::ModeDenied);
    // capability_denied is a mode refusal on any tool; its message is unwrapped as before
    let e = api.tool("t3_thread_organize", json!({})).unwrap_err();
    assert!(matches!(e, T3Error::ModeDenied { .. }), "{e:?}");
    assert!(e.msg().starts_with("Only a caller"));
    // "limit" alone is not a mode refusal
    let e = api.tool("t3_thread_list", json!({})).unwrap_err();
    assert!(matches!(e, T3Error::Tool { .. }), "{e:?}");
    let e = api.tool("t3_thread_launch", json!({})).unwrap_err();
    assert!(matches!(e, T3Error::Tool { .. }), "{e:?}");
    // the wording on a tool that can't be mode-gated stays a plain failure
    assert!(matches!(T3Error::from_tool("t3_thread_read", "above what this caller may change"), T3Error::Tool { .. }));
    let e = api.tool("old", json!({})).unwrap_err();
    assert!(matches!(e, T3Error::VersionMismatch { .. }), "{e:?}");
    assert_eq!(e.kind(), ErrorKind::T3);
    let p = e.to_proto();
    assert_eq!((p.kind, p.tool.as_deref()), (ErrorKind::T3, Some("old")));
    // T3's missing-thread failure, by code or by its wording
    let e = T3Error::from_tool_code("t3_thread_read", Some("thread_not_found"), "Thread 'x' was not found.");
    assert_eq!(e, T3Error::NotFound("Thread 'x' was not found.".into()));
    assert_eq!(e.kind(), ErrorKind::NotFound);
    assert!(matches!(T3Error::from_tool("t3_thread_read", "Thread 'a:b' was not found."), T3Error::NotFound(_)));
    assert!(matches!(
        T3Error::from_tool(
            "t3_thread_read",
            "Thread mcp:launch:x is no longer available. Thread ids belong to one environment."
        ),
        T3Error::NotFound(_)
    ));
    // unknown tools are tool errors too
    assert!(matches!(api.tool("nope", json!({})), Err(T3Error::Tool { .. })));
}

#[test]
fn transport_failures_retry_then_give_up() {
    let srv = server();
    srv.reply("x", json!({"ok": true}));
    // two failures are retried away
    srv.with(|s| s.fail_next.extend([500, 502]));
    assert!(srv.client().tool("x", json!({})).is_ok());
    // three are not
    srv.with(|s| s.fail_next.extend([500, 500, 500]));
    let e = srv.client().tool("x", json!({})).unwrap_err();
    assert_eq!(e, T3Error::Transport("x: HTTP 500".into()));
    assert_eq!(e.kind(), ErrorKind::Transport);
    // garbage bodies
    srv.on("g", |_| ToolReply::Garbage);
    assert!(matches!(srv.client().tool("g", json!({})), Err(T3Error::Transport(_))));
    // nothing listening
    let addr = srv.addr;
    drop(srv);
    std::thread::sleep(Duration::from_millis(50));
    let mut api = T3::connect(format!("http://{addr}/mcp"), "tok");
    api.retry_backoff = Duration::ZERO;
    assert!(matches!(api.tool("x", json!({})), Err(T3Error::Transport(_))));
}

#[test]
fn projects_page_and_filter() {
    let srv = server();
    srv.on("t3_project_list", |a| match a.i("cursor") {
        0 => ToolReply::Ok(
            json!({"projects": [{"id": "p1"}, {"id": "p2", "archivedAt": "2026-01-01"}], "nextCursor": 2}),
        ),
        _ => ToolReply::Ok(json!({"projects": [{"id": "p3"}, {"id": "p4", "deletedAt": "x"}], "nextCursor": null})),
    });
    let ps = srv.client().projects(Some("e2")).unwrap();
    let ids: Vec<&str> = ps.iter().map(|p| p.st("id")).collect();
    assert_eq!(ids, ["p1", "p3"]);
    assert_eq!(srv.calls_of("t3_project_list")[0].args.st("environmentId"), "e2");
}

#[test]
fn thread_list_current_server() {
    let srv = server();
    srv.reply("t3_thread_list", json!({"threads": [{"threadId": "a"}]}));
    let api = srv.client();
    let l = api.thread_list(None, Some(false), 100, None).unwrap();
    assert_eq!((l.threads.len(), l.legacy, l.skipped), (1, false, 0));
    let a = &srv.calls()[0].args;
    assert_eq!(Value::Object(a.clone()), json!({"allProjects": true, "settled": false, "limit": 100}));
    assert!(api.legacy.lock().unwrap().is_empty());
}

/// An older linked server: no allProjects, and thread "bad" in p1 can't be decoded.
#[test]
fn thread_list_older_server_pages_and_skips() {
    let srv = server();
    let mismatch = || ToolReply::ToolError("Decoding failed: did not match this version".into());
    srv.on("t3_thread_list", move |a| {
        if a.b("allProjects") {
            return mismatch();
        }
        // p1 holds 4 threads, newest first; index 2 is the broken one
        let rows: Vec<Value> = match a.st("projectId") {
            "p1" => (0..4)
                .map(|i| json!({"threadId": format!("p1-{i}"), "updatedAt": format!("2026-01-0{}", 9 - i)}))
                .collect(),
            "p2" => vec![json!({"threadId": "p2-0", "updatedAt": "2026-01-08T12"})],
            _ => vec![],
        };
        let (c, n) = (a.i("cursor") as usize, a.i("limit") as usize);
        let page: Vec<Value> = rows.into_iter().skip(c).take(n).collect();
        if page.iter().any(|r| r.st("threadId") == "p1-2") {
            return mismatch();
        }
        ToolReply::Ok(json!({"threads": page}))
    });
    srv.reply("t3_project_list", json!({"projects": [{"id": "p1"}, {"id": "p2"}]}));
    let api = srv.client();
    let rows = api.threads(Some("e2"), Some(false), 4, None).unwrap();
    let ids: Vec<&str> = rows.iter().map(|r| r.st("threadId")).collect();
    assert_eq!(ids, ["p1-0", "p2-0", "p1-1", "p1-3"], "merged newest first, truncated to the limit");
    assert!(api.legacy.lock().unwrap().contains("e2"));
    assert_eq!(api.skipped.lock().unwrap().get("e2"), Some(&1));
    let per_project = srv.calls_of("t3_thread_list").into_iter().filter(|c| c.args.st("projectId") == "p1").count();
    assert!(per_project > 1, "the failing page was split");
    // project ids given: no project listing
    let before = srv.calls_of("t3_project_list").len();
    api.threads(Some("e2"), None, 10, Some(vec!["p2".into()])).unwrap();
    assert_eq!(srv.calls_of("t3_project_list").len(), before);
    // a non-version error on a page is passed on
    srv.on("t3_thread_list", |a| {
        if a.b("allProjects") {
            ToolReply::ToolError("did not match this version".into())
        } else {
            ToolReply::ToolError("boom".into())
        }
    });
    assert_eq!(api.threads(Some("e2"), None, 10, Some(vec!["p2".into()])).unwrap_err().msg(), "boom");
}

#[test]
fn works_through_dyn() {
    let srv = server();
    srv.reply("t3_environment_links", json!({"environmentId": "e1"}));
    let api: Box<dyn T3Api> = Box::new(srv.client());
    assert_eq!(api.environments().unwrap().0, "e1");
    let shared = std::sync::Arc::new(srv.client());
    assert_eq!(shared.environments().unwrap().1.len(), 1);
}

#[test]
fn oauth_flow_against_the_fake() {
    let srv = server();
    let origin = srv.origin();
    let tok = login_flow(&origin, Duration::from_secs(20), |url| {
        // play the browser: approve, and come back to the loopback redirect with the code
        let u = url::Url::parse(url).unwrap();
        let q: std::collections::HashMap<String, String> = u.query_pairs().into_owned().collect();
        assert!(url.starts_with(&format!("{origin}/authorize")));
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["resource"], format!("{origin}/mcp"));
        let back = format!("{}?code={FAKE_CODE}&state={}", q["redirect_uri"], q["state"]);
        std::thread::spawn(move || {
            let body = ureq::get(&back).call().unwrap().into_string().unwrap();
            assert!(body.contains("signed in"));
        });
    })
    .unwrap();
    assert_eq!(tok, FAKE_OAUTH_TOKEN);
    let reqs = srv.with(|s| s.token_requests.clone());
    assert_eq!(reqs[0]["client_id"], "fake-client");
    assert_eq!(reqs[0]["grant_type"], "authorization_code");
    assert!(srv.with(|s| s.registrations[0]["client_name"].as_str().unwrap().starts_with("t3code-nvim (")));
}

#[test]
fn oauth_refusal_and_state_mismatch() {
    let srv = server();
    let e = login_flow(&srv.origin(), Duration::from_secs(20), |url| {
        let u = url::Url::parse(url).unwrap();
        let q: std::collections::HashMap<String, String> = u.query_pairs().into_owned().collect();
        let back = format!("{}?error=access_denied&error_description=nope&state={}", q["redirect_uri"], q["state"]);
        std::thread::spawn(move || {
            let _ = ureq::get(&back).call();
        });
    })
    .unwrap_err();
    assert_eq!(e.msg(), "not approved: nope");
    let e = login_flow(&srv.origin(), Duration::from_secs(20), |url| {
        let u = url::Url::parse(url).unwrap();
        let q: std::collections::HashMap<String, String> = u.query_pairs().into_owned().collect();
        let back = format!("{}?code={FAKE_CODE}&state=forged", q["redirect_uri"]);
        std::thread::spawn(move || {
            let _ = ureq::get(&back).call();
        });
    })
    .unwrap_err();
    assert_eq!(e.msg(), "not approved: state mismatch");
    assert!(srv.with(|s| s.token_requests.is_empty()), "no token traded");
}

#[test]
fn error_kinds_map_to_proto() {
    let cases = [
        (T3Error::NeedLogin("x".into()), ErrorKind::NeedLogin),
        (T3Error::ModeDenied { tool: "t".into(), message: "m".into() }, ErrorKind::ModeDenied),
        (T3Error::VersionMismatch { tool: "t".into(), message: "m".into() }, ErrorKind::T3),
        (T3Error::Transport("x".into()), ErrorKind::Transport),
        (T3Error::Tool { tool: "t".into(), message: "m".into() }, ErrorKind::T3),
        (T3Error::NotFound("x".into()), ErrorKind::NotFound),
        (T3Error::Local("x".into()), ErrorKind::Transport),
    ];
    for (e, k) in cases {
        let p: t3code_nvim_proto::ProtoError = e.clone().into();
        assert_eq!(p.kind, k);
        assert_eq!(p.message, e.msg());
        assert_eq!(p.tool.as_deref(), e.tool());
    }
}

#[test]
fn origin_from_runtime_file() {
    assert_eq!(paths::origin_of(&json!({"origin": "http://x:1"})).as_deref(), Some("http://x:1"));
    assert_eq!(paths::origin_of(&json!({"port": 3773})).as_deref(), Some("http://127.0.0.1:3773"));
    assert_eq!(paths::origin_of(&json!({"port": null})), None);
    assert_eq!(T3::connect("http://a:1/mcp", "").origin(), "http://a:1");
}

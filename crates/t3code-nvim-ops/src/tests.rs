use crate::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use t3code_nvim_mcp::{T3Error, R};
use t3code_nvim_model::Env;

// ── fakes ──────────────────────────────────────────────────────────────────

#[derive(Default)]
struct FakeUploads {
    log: Mutex<Vec<String>>,
    posted: Mutex<Vec<(String, String, Vec<u8>)>>,
    attachments: Mutex<Vec<(String, String, Vec<Value>)>>,
    texts: Mutex<Vec<(String, String, String)>>,
    launches: Mutex<Vec<Value>>,
    fail_post: bool,
}

impl Uploads for FakeUploads {
    fn prepare_upload(&self, kind: &str, name: &str, mime: &str, size: usize) -> R<PreparedUpload> {
        let mut log = self.log.lock().unwrap();
        log.push(format!("prepare {kind} {name} {mime} {size}"));
        Ok(PreparedUpload { attachment_id: format!("att-{}", log.len()), url: format!("http://t3/up/{}", log.len()) })
    }
    fn post(&self, url: &str, mime: &str, data: &[u8]) -> R<()> {
        if self.fail_post {
            return Err(T3Error::Transport("connection refused".into()));
        }
        self.posted.lock().unwrap().push((url.into(), mime.into(), data.to_vec()));
        Ok(())
    }
    fn send_attachments(&self, thread_id: &str, message: &str, attachments: &[Value]) -> R<()> {
        self.attachments.lock().unwrap().push((thread_id.into(), message.into(), attachments.to_vec()));
        Ok(())
    }
    fn send_text(&self, env: Option<&str>, thread_id: &str, message: &str) -> R<()> {
        self.texts.lock().unwrap().push((env.unwrap_or("").into(), thread_id.into(), message.into()));
        Ok(())
    }
    fn launch(&self, args: &Value) -> R<t3code_nvim_model::Obj> {
        let mut l = self.launches.lock().unwrap();
        l.push(args.clone());
        Ok(t3code_nvim_model::obj(json!({"threadId": format!("new-{}", l.len())})))
    }
}

/// A fake `ssh`: records each call's args (one per line) and stdin under `calls/<n>/`, serves
/// `serve` on stdout for fetches, prints `stderr`, exits with `exit` (default 0).
struct FakeSsh {
    dir: tempfile::TempDir,
}

impl FakeSsh {
    fn new() -> FakeSsh {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().display();
        let script = format!(
            r#"#!/bin/sh
d='{d}'
n=$(ls "$d/calls" 2>/dev/null | wc -l | tr -d ' ')
mkdir -p "$d/calls/$n"
for a in "$@"; do printf '%s\n' "$a"; done > "$d/calls/$n/args"
for last; do :; done
case "$last" in
  *"cat > "*) cat > "$d/calls/$n/stdin" ;;
  *) [ -f "$d/serve" ] && cat "$d/serve" ;;
esac
[ -f "$d/stderr" ] && cat "$d/stderr" >&2
exit $(cat "$d/exit" 2>/dev/null || echo 0)
"#
        );
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        write_script(&bin.join("ssh"), &script);
        FakeSsh { dir }
    }

    fn remote(&self) -> SshRemoteFiles {
        let mut r = SshRemoteFiles::new(self.dir.path().join("ctl"));
        r.program = self.dir.path().join("bin/ssh").into();
        r
    }

    fn set(&self, name: &str, content: &[u8]) {
        std::fs::write(self.dir.path().join(name), content).unwrap();
    }

    fn call(&self, n: usize) -> (Vec<String>, Option<Vec<u8>>) {
        let c = self.dir.path().join(format!("calls/{n}"));
        let args = std::fs::read_to_string(c.join("args")).unwrap().lines().map(String::from).collect();
        (args, std::fs::read(c.join("stdin")).ok())
    }

    fn calls(&self) -> usize {
        std::fs::read_dir(self.dir.path().join("calls")).map(|d| d.count()).unwrap_or(0)
    }
}

fn env(local: bool) -> Env {
    Env { id: if local { "e-local" } else { "e-remote" }.into(), label: "devbox".into(), local }
}

/// Write an executable script without leaving it open for writing when it is run: to a temp
/// name, closed, made executable, then renamed into place.
fn write_script(path: &Path, text: &str) {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp).unwrap();
        f.write_all(text.as_bytes()).unwrap();
        f.sync_all().unwrap();
    }
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}

fn write(dir: &Path, name: &str, data: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
}

// ── pure-ish helpers ───────────────────────────────────────────────────────

#[test]
fn keys_match_python() {
    // values computed with the Python t3code-nvim
    assert_eq!(text_key("t1", " hello \n"), sha1_smol::Sha1::from("t1\nhello").digest().to_string());
    assert_eq!(shell_quote("/tmp/t3code-nvim/a b.png"), "'/tmp/t3code-nvim/a b.png'");
    assert_eq!(shell_quote("/tmp/t3code-nvim/ab.png"), "/tmp/t3code-nvim/ab.png");
    assert_eq!(shell_quote(""), "''");
    assert_eq!(shell_quote("it's"), "'it'\"'\"'s'");
    let p = remote_cache_path(Path::new("/c"), "env", "/tmp/x.PNG");
    assert_eq!(p.extension().unwrap(), "png");
    assert_eq!(p.file_stem().unwrap().len(), 16);
}

#[test]
fn ssh_host_lookup() {
    let d = tempfile::tempdir().unwrap();
    let hosts = d.path().join("hosts.json");
    let e = env(false);
    assert_eq!(ssh_host(&e, &hosts), "devbox", "no file: the label");
    std::fs::write(&hosts, r#"{"devbox": "dev.tail"}"#).unwrap();
    assert_eq!(ssh_host(&e, &hosts), "dev.tail");
    std::fs::write(&hosts, r#"{"devbox": "dev.tail", "e-remote": "by-id"}"#).unwrap();
    assert_eq!(ssh_host(&e, &hosts), "by-id", "the env id wins");
    std::fs::write(&hosts, "garbage").unwrap();
    assert_eq!(ssh_host(&e, &hosts), "devbox");
}

#[test]
fn image_map_compatible_file() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("sub/images.json");
    let m = ImageMap::new(&path);
    assert_eq!(m.load(), json!({"by_text": {}, "by_remote": {}}));
    let img = write(d.path(), "a.png", b"png");
    m.remember_sent("t1", "hi ", &[img.to_string_lossy().into_owned(), "/gone.png".into()]);
    m.remember_remote("/tmp/t3code-nvim/abc.png", "/home/me/a.png");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(v["by_text"][text_key("t1", "hi")], json!([img.to_string_lossy(), "/gone.png"]));
    assert_eq!(v["by_remote"]["/tmp/t3code-nvim/abc.png"], "/home/me/a.png");
    let loaded = m.load();
    assert_eq!(images::sent_with(&loaded, "t1", "\nhi\n"), [img.to_string_lossy()], "missing files dropped");
    assert_eq!(images::by_remote(&loaded, "/tmp/t3code-nvim/abc.png"), Some("/home/me/a.png"));
    // an old file with only one section keeps it and gains the other
    std::fs::write(&path, r#"{"by_remote": {"r": "l"}}"#).unwrap();
    m.remember_sent("t", "x", &[]);
    let v = m.load();
    assert_eq!(v["by_remote"]["r"], "l");
    assert!(v["by_text"].is_object());
}

// ── ssh ────────────────────────────────────────────────────────────────────

#[test]
fn ssh_copy_args_and_stdin() {
    let ssh = FakeSsh::new();
    let d = tempfile::tempdir().unwrap();
    let f = write(d.path(), "a b.txt", b"hello");
    ssh.remote().copy_to("dev.tail", &f, "/tmp/t3code-nvim/x y.txt").unwrap();
    let (args, stdin) = ssh.call(0);
    let ctl = format!("ControlPath={}", ssh.dir.path().join("ctl/ssh-%C").display());
    assert_eq!(
        args,
        [
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=8",
            "-o",
            "ControlMaster=auto",
            "-o",
            &ctl,
            "-o",
            "ControlPersist=120",
            "--",
            "dev.tail",
            "mkdir -p /tmp/t3code-nvim && cat > '/tmp/t3code-nvim/x y.txt'",
        ]
    );
    // a host that would be an option is refused before ssh runs
    let n = ssh.calls();
    for bad in ["-oProxyCommand=touch /tmp/pwned", "", "a b"] {
        assert!(matches!(ssh.remote().copy_to(bad, &f, "/tmp/t3code-nvim/q"), Err(T3Error::Local(_))), "{bad:?}");
        assert!(ssh.remote().fetch(bad, "/x", &d.path().join("o"), 10).is_err());
    }
    assert_eq!(ssh.calls(), n, "ssh never ran");
    assert_eq!(stdin.as_deref(), Some(b"hello".as_slice()));
    // failure: stderr comes back as the error
    ssh.set("exit", b"255");
    ssh.set("stderr", b"ssh: Could not resolve hostname\n");
    let e = ssh.remote().copy_to("nohost", &f, "/tmp/t3code-nvim/z").unwrap_err();
    assert_eq!(e, T3Error::Transport("ssh: Could not resolve hostname".into()));
    // the local file missing
    assert!(matches!(ssh.remote().copy_to("h", Path::new("/nope/x"), "/tmp/t3code-nvim/z"), Err(T3Error::Local(_))));
}

#[test]
fn ssh_fetch() {
    let ssh = FakeSsh::new();
    let d = tempfile::tempdir().unwrap();
    ssh.set("serve", b"\x89PNG data");
    let local = d.path().join("cache/remote/abc.png");
    ssh.remote().fetch("dev", "/home/u/shot.png", &local, MAX_FETCH).unwrap();
    assert_eq!(std::fs::read(&local).unwrap(), b"\x89PNG data");
    assert!(!local.with_extension("png.part").exists());
    let (args, _) = ssh.call(0);
    assert_eq!(
        args.last().unwrap(),
        &format!(
            "test -f /home/u/shot.png && test $(stat -c %s /home/u/shot.png) -le {MAX_FETCH} && cat /home/u/shot.png"
        )
    );
    // too big / missing remotely: the remote test fails, nothing is written
    ssh.set("exit", b"1");
    let other = d.path().join("cache/remote/def.png");
    assert!(ssh.remote().fetch("dev", "/big.png", &other, 10).is_err());
    assert!(!other.exists());
    // success but empty output counts as a failure
    ssh.set("exit", b"0");
    ssh.set("serve", b"");
    assert!(ssh.remote().fetch("dev", "/empty.png", &other, 10).is_err());
}

#[test]
fn ssh_timeout() {
    let ssh = FakeSsh::new();
    // a script that hangs
    let slow = ssh.dir.path().join("bin/slow");
    write_script(&slow, "#!/bin/sh\nexec sleep 5\n");
    let mut r = ssh.remote();
    r.program = slow.into();
    r.timeout = std::time::Duration::from_millis(200);
    let d = tempfile::tempdir().unwrap();
    let f = write(d.path(), "a", b"x");
    assert_eq!(r.copy_to("h", &f, "/tmp/t3code-nvim/a").unwrap_err().msg(), "timed out");
}

#[test]
fn ssh_that_cannot_run_says_so() {
    let ssh = FakeSsh::new();
    let mut r = ssh.remote();
    r.program = ssh.dir.path().join("bin/missing").into();
    let d = tempfile::tempdir().unwrap();
    let f = write(d.path(), "a", b"x");
    let e = r.copy_to("h", &f, "/tmp/t3code-nvim/a").unwrap_err();
    assert!(matches!(e, T3Error::Transport(_)), "{e:?}");
    assert!(e.msg().starts_with("could not run ") && e.msg().contains("bin/missing"), "{}", e.msg());
    let e = r.fetch("h", "/x.png", &d.path().join("x.png"), 10).unwrap_err();
    assert!(e.msg().starts_with("could not run "), "{}", e.msg());
}

// ── send_with_files ────────────────────────────────────────────────────────

struct Setup {
    dir: tempfile::TempDir,
    ssh: FakeSsh,
    up: FakeUploads,
}

impl Setup {
    fn new() -> Setup {
        Setup { dir: tempfile::tempdir().unwrap(), ssh: FakeSsh::new(), up: FakeUploads::default() }
    }
    fn images(&self) -> ImageMap {
        ImageMap::new(self.dir.path().join("images.json"))
    }
    fn send(&self, env: &Env, text: &str, files: &[FileSpec]) -> R<String> {
        let (remote, images, hosts) = (self.ssh.remote(), self.images(), self.dir.path().join("hosts.json"));
        let ctx =
            SendCtx { env, thread_id: "th1", uploads: &self.up, remote: &remote, images: &images, hosts_file: &hosts };
        send_with_files(&ctx, text, files)
    }
    fn file(&self, name: &str, data: &[u8]) -> FileSpec {
        FileSpec { path: write(self.dir.path(), name, data).to_string_lossy().into_owned(), name: None }
    }
}

#[test]
fn local_send_uploads_attachments() {
    let s = Setup::new();
    let img = s.file("shot.png", b"PNGDATA");
    let mut doc = s.file("notes.txt", b"hello");
    doc.name = Some("renamed.txt".into());
    let info = s.send(&env(true), "look", &[img.clone(), doc]).unwrap();
    assert_eq!(info, "sent with 2 attachment(s)");
    assert_eq!(
        *s.up.log.lock().unwrap(),
        ["prepare image shot.png image/png 7", "prepare file renamed.txt text/plain 5"]
    );
    let posted = s.up.posted.lock().unwrap();
    assert_eq!(posted[0], ("http://t3/up/1".into(), "image/png".into(), b"PNGDATA".to_vec()));
    let (tid, msg, atts) = s.up.attachments.lock().unwrap()[0].clone();
    assert_eq!((tid.as_str(), msg.as_str()), ("th1", "look"));
    assert_eq!(
        atts,
        [
            json!({"type": "image", "id": "att-1", "name": "shot.png", "mimeType": "image/png", "sizeBytes": 7}),
            json!({"type": "file", "id": "att-2", "name": "renamed.txt", "mimeType": "text/plain", "sizeBytes": 5}),
        ]
    );
    // only the image is remembered, under the message's key
    let m = s.images().load();
    assert_eq!(m["by_text"][text_key("th1", "look")], json!([img.path]));
    assert_eq!(s.ssh.calls(), 0, "no ssh for local threads");
    assert!(s.up.texts.lock().unwrap().is_empty());
}

#[test]
fn local_send_upload_failure_names_the_file() {
    let mut s = Setup::new();
    s.up.fail_post = true;
    let f = s.file("a.png", b"x");
    let e = s.send(&env(true), "t", &[f]).unwrap_err();
    assert_eq!(e.msg(), "uploading a.png: connection refused");
    assert!(s.up.attachments.lock().unwrap().is_empty());
}

#[test]
fn missing_file_is_not_found() {
    let s = Setup::new();
    let e = s.send(&env(true), "t", &[FileSpec { path: "/nope/x.png".into(), name: None }]).unwrap_err();
    assert_eq!(e, T3Error::NotFound("no such file: /nope/x.png".into()));
    assert!(s.up.log.lock().unwrap().is_empty());
}

#[test]
fn remote_send_copies_over_ssh_and_tells_the_agent() {
    let s = Setup::new();
    std::fs::write(s.dir.path().join("hosts.json"), r#"{"devbox": "dev.tail"}"#).unwrap();
    let img = s.file("Shot.PNG", b"IMG");
    let doc = s.file("log.txt", b"LOG");
    let info = s.send(&env(false), "see these  \n", &[img.clone(), doc]).unwrap();
    assert_eq!(info, "sent; 2 file(s) copied to dev.tail:/tmp/t3code-nvim");
    assert_eq!(s.ssh.calls(), 2);
    let (a0, in0) = s.ssh.call(0);
    assert_eq!(a0[a0.len() - 2], "dev.tail");
    assert_eq!(in0.unwrap(), b"IMG");
    let remote0 = a0.last().unwrap().strip_prefix("mkdir -p /tmp/t3code-nvim && cat > ").unwrap().to_string();
    assert!(
        remote0.starts_with("/tmp/t3code-nvim/")
            && remote0.ends_with(".png")
            && remote0.len() == "/tmp/t3code-nvim/".len() + 12 + 4
    );
    let (a1, _) = s.ssh.call(1);
    let remote1 = a1.last().unwrap().strip_prefix("mkdir -p /tmp/t3code-nvim && cat > ").unwrap().to_string();
    let (env_id, tid, msg) = s.up.texts.lock().unwrap()[0].clone();
    assert_eq!((env_id.as_str(), tid.as_str()), ("e-remote", "th1"));
    assert_eq!(
        msg,
        format!(
            "see these\n\n[Attached image \"Shot.PNG\" is saved at: {remote0}]\n[Attached file \"log.txt\" is saved at: {remote1}]"
        )
    );
    // the agent's view of the image maps back to the local file
    assert_eq!(s.images().load()["by_remote"][&remote0], json!(img.path));
    assert!(s.up.attachments.lock().unwrap().is_empty());
}

#[test]
fn remote_send_without_text() {
    let s = Setup::new();
    let f = s.file("a.txt", b"x");
    s.send(&env(false), "  ", &[f]).unwrap();
    let msg = s.up.texts.lock().unwrap()[0].2.clone();
    assert!(msg.starts_with("[Attached file \"a.txt\""), "{msg}");
}

#[test]
fn remote_send_ssh_failure_explains_hosts_json() {
    let s = Setup::new();
    s.ssh.set("exit", b"255");
    s.ssh.set("stderr", b"Permission denied (publickey).");
    let f = s.file("a.txt", b"x");
    let e = s.send(&env(false), "t", &[f]).unwrap_err();
    assert_eq!(
        e.msg(),
        format!(
            "copying a.txt to devbox over SSH failed: Permission denied (publickey). (set the SSH host for devbox in {})",
            s.dir.path().join("hosts.json").display()
        )
    );
    assert!(s.up.texts.lock().unwrap().is_empty(), "nothing sent");
}

#[test]
fn local_launch_carries_the_attachments() {
    let s = Setup::new();
    let img = s.file("shot.png", b"PNG");
    let (remote, images, hosts) = (s.ssh.remote(), s.images(), s.dir.path().join("hosts.json"));
    let e = env(true);
    let ctx = SendCtx { env: &e, thread_id: "", uploads: &s.up, remote: &remote, images: &images, hosts_file: &hosts };
    let (tid, note) = launch_with_files(
        &ctx,
        json!({"projectId": "p1", "message": "look", "title": "look"}),
        std::slice::from_ref(&img),
    )
    .unwrap();
    assert_eq!((tid.as_str(), note.as_str()), ("new-1", "started with 1 attachment(s)"));
    let args = s.up.launches.lock().unwrap()[0].clone();
    assert_eq!(args["message"], "look");
    assert_eq!(args["projectId"], "p1");
    assert_eq!(
        args["attachments"],
        json!([{"type": "image", "id": "att-1", "name": "shot.png", "mimeType": "image/png", "sizeBytes": 3}])
    );
    assert!(
        s.up.attachments.lock().unwrap().is_empty() && s.up.texts.lock().unwrap().is_empty(),
        "one launch, no extra message"
    );
    assert_eq!(s.images().load()["by_text"][text_key("new-1", "look")], json!([img.path]));
}

#[test]
fn remote_launch_copies_first_and_tells_the_agent() {
    let s = Setup::new();
    let f = s.file("log.txt", b"LOG");
    let (remote, images, hosts) = (s.ssh.remote(), s.images(), s.dir.path().join("hosts.json"));
    let e = env(false);
    let ctx = SendCtx { env: &e, thread_id: "", uploads: &s.up, remote: &remote, images: &images, hosts_file: &hosts };
    let (tid, note) =
        launch_with_files(&ctx, json!({"environmentId": "e-remote", "message": "read it"}), &[f]).unwrap();
    assert_eq!((tid.as_str(), note.as_str()), ("new-1", "started; 1 file(s) copied to devbox:/tmp/t3code-nvim"));
    assert_eq!(s.ssh.calls(), 1);
    let args = s.up.launches.lock().unwrap()[0].clone();
    assert!(args.get("attachments").is_none());
    let msg = args["message"].as_str().unwrap();
    assert!(msg.starts_with("read it\n\n[Attached file \"log.txt\" is saved at: /tmp/t3code-nvim/"), "{msg}");
}

#[test]
fn launch_with_a_missing_file_launches_nothing() {
    let s = Setup::new();
    let (remote, images, hosts) = (s.ssh.remote(), s.images(), s.dir.path().join("hosts.json"));
    let e = env(true);
    let ctx = SendCtx { env: &e, thread_id: "", uploads: &s.up, remote: &remote, images: &images, hosts_file: &hosts };
    let bad = FileSpec { path: "/nope/x.png".into(), name: None };
    assert!(launch_with_files(&ctx, json!({"message": "m"}), &[bad]).is_err());
    assert!(s.up.launches.lock().unwrap().is_empty());
}

#[test]
fn file_specs() {
    assert_eq!(
        FileSpec::from_value(&json!({"path": "~/a", "name": "b"})),
        FileSpec { path: "~/a".into(), name: Some("b".into()) }
    );
    assert_eq!(FileSpec::from_value(&json!({"path": "/a", "name": ""})).name, None);
    let r = t3code_nvim_proto::FileRef::Path { path: "/x".into(), name: None };
    assert_eq!(FileSpec::from_ref(&r).unwrap().path, "/x");
    assert!(FileSpec::from_ref(&t3code_nvim_proto::FileRef::Data { data_b64: "".into(), name: "n".into() }).is_none());
    assert_eq!(expand_user("/abs"), PathBuf::from("/abs"));
    assert_eq!(expand_user("~/x"), t3code_nvim_mcp::paths::home().join("x"));
}

// ── T3Uploads against the fake MCP server ──────────────────────────────────

#[test]
fn t3_uploads_over_fake_mcp() {
    use t3code_nvim_mcp::fake::FakeMcp;
    let srv = FakeMcp::start("tok");
    srv.reply("t3_attachment_prepare_upload", json!({"attachmentId": "A1", "relativeUrl": "/attachments/A1"}));
    srv.reply("t3_thread_send_attachments", json!({}));
    let up = T3Uploads { api: srv.client(), origin: srv.origin() + "/", token: "tok".into() };
    let s = Setup::new();
    let img = s.file("p.png", b"BYTES");
    let (remote, images, hosts) = (s.ssh.remote(), s.images(), s.dir.path().join("hosts.json"));
    let ctx = SendCtx {
        env: &env(true),
        thread_id: "th9",
        uploads: &up,
        remote: &remote,
        images: &images,
        hosts_file: &hosts,
    };
    assert_eq!(send_with_files(&ctx, "hi", &[img]).unwrap(), "sent with 1 attachment(s)");
    let ups = srv.with(|s| s.uploads.clone());
    assert_eq!(ups.len(), 1);
    assert_eq!(
        (ups[0].path.as_str(), ups[0].content_type.as_str(), ups[0].auth.as_str()),
        ("/attachments/A1", "image/png", "Bearer tok")
    );
    assert_eq!(ups[0].body, b"BYTES");
    let prep = &srv.calls_of("t3_attachment_prepare_upload")[0].args;
    assert_eq!(
        Value::Object(prep.clone()),
        json!({"upload": {"type": "image", "name": "p.png", "mimeType": "image/png", "sizeBytes": 5}})
    );
    let sent = &srv.calls_of("t3_thread_send_attachments")[0].args;
    assert_eq!(sent["threadId"], "th9");
    assert_eq!(sent["attachments"][0]["id"], "A1");
    // an absolute uploadUrl is used as is
    srv.reply(
        "t3_attachment_prepare_upload",
        json!({"attachmentId": "A2", "uploadUrl": format!("{}/abs/A2", srv.origin())}),
    );
    assert_eq!(up.prepare_upload("file", "n", "text/plain", 1).unwrap().url, format!("{}/abs/A2", srv.origin()));
    // send_text's arguments
    srv.reply("t3_thread_send", json!({}));
    up.send_text(Some("e1"), "th9", "yo").unwrap();
    let a = &srv.calls_of("t3_thread_send")[0].args;
    assert_eq!(
        Value::Object(a.clone()),
        json!({"environmentId": "e1", "threadId": "th9", "message": "yo", "mode": "auto"})
    );
    up.send_text(None, "th9", "local").unwrap();
    let a = &srv.calls_of("t3_thread_send")[1].args;
    assert_eq!(Value::Object(a.clone()), json!({"threadId": "th9", "message": "local", "mode": "auto"}));
}

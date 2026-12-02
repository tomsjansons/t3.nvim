//! A send with attachments, local or linked.
use crate::files::{prepare, suffix_lower, FileSpec, Kind};
use crate::images::ImageMap;
use crate::proc::random_hex;
use crate::remote::{ssh_host, RemoteFiles};
use crate::uploads::Uploads;
use serde_json::{json, Value};
use std::path::Path;
use t3code_nvim_mcp::{T3Error, R};
use t3code_nvim_model::text::take;
use t3code_nvim_model::{Env, Get};

/// Everything a send with files needs.
pub struct SendCtx<'a> {
    /// The thread's machine.
    pub env: &'a Env,
    /// The thread.
    pub thread_id: &'a str,
    /// T3's side.
    pub uploads: &'a dyn Uploads,
    /// The linked machines' side.
    pub remote: &'a dyn RemoteFiles,
    /// Where to remember sent images.
    pub images: &'a ImageMap,
    /// `hosts.json`, for the SSH host.
    pub hosts_file: &'a Path,
}

/// Files made ready for a message (see [`stage_files`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Staged {
    /// The message to send: `text` as is (this machine), or with the SSH copies' notes added
    /// (linked machines).
    pub message: String,
    /// T3 attachments (`{type, id, name, mimeType, sizeBytes}`), this machine only.
    pub attachments: Vec<Value>,
    /// The local images among the files (this machine), to remember under the message.
    pub local_images: Vec<String>,
    /// Where the files went, for the user.
    pub note: String,
}

/// Make `files` ready to go with `text` on `ctx.env`, without sending anything.
///
/// Threads on this machine get real T3 attachments (they show in the app and on the phone).
/// Linked machines: T3 can't carry attachments over a link yet, so each file is copied there
/// over SSH and the agent is told where it is, the way T3 words its own attachments.
pub fn stage_files(ctx: &SendCtx, text: &str, files: &[FileSpec]) -> R<Staged> {
    let found = prepare(files)?;
    if ctx.env.local {
        let mut atts = vec![];
        for f in &found {
            let data = std::fs::read(&f.path).map_err(|e| T3Error::Local(format!("{}: {e}", f.path.display())))?;
            let slot = ctx.uploads.prepare_upload(f.kind.as_str(), &f.name, &f.mime, data.len())?;
            ctx.uploads
                .post(&slot.url, &f.mime, &data)
                .map_err(|e| T3Error::Transport(format!("uploading {}: {e}", f.name)))?;
            atts.push(json!({"type": f.kind.as_str(), "id": slot.attachment_id, "name": f.name, "mimeType": f.mime,
                             "sizeBytes": data.len()}));
        }
        let local_images =
            found.iter().filter(|f| f.kind == Kind::Image).map(|f| f.path.to_string_lossy().into_owned()).collect();
        let note = format!("{} attachment(s)", atts.len());
        return Ok(Staged { message: text.to_string(), attachments: atts, local_images, note });
    }
    let host = ssh_host(ctx.env, ctx.hosts_file);
    let mut notes = vec![];
    for f in &found {
        let remote = format!("/tmp/t3code-nvim/{}{}", take(&random_hex(), 12), suffix_lower(&f.path.to_string_lossy()));
        match ctx.remote.copy_to(&host, &f.path, &remote) {
            Ok(()) => {}
            Err(e @ T3Error::Local(_)) => return Err(e), // couldn't open the file here
            Err(e) => {
                return Err(T3Error::Transport(format!(
                    "copying {} to {host} over SSH failed: {} (set the SSH host for {} in {})",
                    f.name,
                    take(e.msg(), 200),
                    ctx.env.label,
                    ctx.hosts_file.display()
                )))
            }
        }
        notes.push(format!("[Attached {} \"{}\" is saved at: {remote}]", f.kind.as_str(), f.name));
        if f.kind == Kind::Image {
            ctx.images.remember_remote(&remote, &f.path.to_string_lossy());
        }
    }
    let message = format!(
        "{}{}",
        if text.trim().is_empty() { String::new() } else { format!("{}\n\n", text.trim_end()) },
        notes.join("\n")
    );
    Ok(Staged {
        message,
        attachments: vec![],
        local_images: vec![],
        note: format!("{} file(s) copied to {host}:/tmp/t3code-nvim", notes.len()),
    })
}

/// Send `text` with `files` to `ctx.thread_id` ([`stage_files`], then the message). Returns
/// the note to show the user.
pub fn send_with_files(ctx: &SendCtx, text: &str, files: &[FileSpec]) -> R<String> {
    let st = stage_files(ctx, text, files)?;
    if ctx.env.local {
        ctx.uploads.send_attachments(ctx.thread_id, &st.message, &st.attachments)?;
        if !st.local_images.is_empty() {
            ctx.images.remember_sent(ctx.thread_id, text, &st.local_images);
        }
        return Ok(format!("sent with {}", st.note));
    }
    ctx.uploads.send_text(Some(&ctx.env.id), ctx.thread_id, &st.message)?;
    Ok(format!("sent; {}", st.note))
}

/// Start a thread whose first message carries `files`: `args` are `t3_thread_launch`'s
/// (built by the hub, `message` included). This machine: the attachments go in the launch
/// itself. Linked machines: the files are copied over SSH first and the message says where.
/// `ctx.thread_id` is not used. Returns the new thread's id and the note to show.
pub fn launch_with_files(ctx: &SendCtx, mut args: Value, files: &[FileSpec]) -> R<(String, String)> {
    let text = args.get("message").and_then(Value::as_str).unwrap_or("").to_string();
    let st = stage_files(ctx, &text, files)?;
    if ctx.env.local {
        args["attachments"] = Value::Array(st.attachments.clone());
    } else {
        args["message"] = Value::from(st.message.clone());
    }
    let d = ctx.uploads.launch(&args)?;
    let tid = d.st("threadId").to_string();
    if tid.is_empty() {
        return Err(T3Error::Tool { tool: "t3_thread_launch".into(), message: "no thread id in the answer".into() });
    }
    if !st.local_images.is_empty() {
        ctx.images.remember_sent(&tid, &text, &st.local_images);
    }
    let note = if ctx.env.local { format!("started with {}", st.note) } else { format!("started; {}", st.note) };
    Ok((tid, note))
}

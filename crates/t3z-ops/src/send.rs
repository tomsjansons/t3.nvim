//! A send with attachments, local or linked.
use crate::files::{prepare, suffix_lower, FileSpec, Kind};
use crate::images::ImageMap;
use crate::proc::random_hex;
use crate::remote::{ssh_host, RemoteFiles};
use crate::uploads::Uploads;
use serde_json::json;
use std::path::Path;
use t3z_mcp::{T3Error, R};
use t3z_model::text::take;
use t3z_model::Env;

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

/// Send `text` with `files`. Returns the note to show the user.
///
/// Threads on this machine get real T3 attachments (they show in the app and on the phone).
/// Linked machines: T3 can't carry attachments over a link yet, so each file is copied there
/// over SSH and the agent is told where it is, the way T3 words its own attachments.
pub fn send_with_files(ctx: &SendCtx, text: &str, files: &[FileSpec]) -> R<String> {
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
        ctx.uploads.send_attachments(ctx.thread_id, text, &atts)?;
        let local: Vec<String> =
            found.iter().filter(|f| f.kind == Kind::Image).map(|f| f.path.to_string_lossy().into_owned()).collect();
        if !local.is_empty() {
            ctx.images.remember_sent(ctx.thread_id, text, &local);
        }
        return Ok(format!("sent with {} attachment(s)", atts.len()));
    }
    let host = ssh_host(ctx.env, ctx.hosts_file);
    let mut notes = vec![];
    for f in &found {
        let remote = format!("/tmp/t3z/{}{}", take(&random_hex(), 12), suffix_lower(&f.path.to_string_lossy()));
        match ctx.remote.copy_to(&host, &f.path, &remote) {
            Ok(()) => {}
            Err(e @ T3Error::Local(_)) => return Err(e), // couldn't open the file here
            Err(e) => return Err(T3Error::Transport(format!(
                "copying {} to {host} over SSH failed: {} (set the SSH host for {} in {})",
                f.name,
                take(e.msg(), 200),
                ctx.env.label,
                ctx.hosts_file.display()
            ))),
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
    ctx.uploads.send_text(Some(&ctx.env.id), ctx.thread_id, &message)?;
    Ok(format!("sent; {} file(s) copied to {host}:/tmp/t3z", notes.len()))
}

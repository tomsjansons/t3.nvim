//! T3's own attachments, for threads on this machine.
use serde_json::{json, Value};
use std::time::Duration;
use t3code_nvim_mcp::{T3Api, T3ApiExt, T3Error, R};
use t3code_nvim_model::Get;

/// An upload slot from `t3_attachment_prepare_upload`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedUpload {
    /// The attachment's id, for `t3_thread_send_attachments`.
    pub attachment_id: String,
    /// Where to POST the bytes (absolute).
    pub url: String,
}

/// The T3 side of a send: attachment uploads and the messages themselves.
pub trait Uploads: Send + Sync {
    /// Ask for an upload slot.
    fn prepare_upload(&self, kind: &str, name: &str, mime: &str, size: usize) -> R<PreparedUpload>;
    /// POST the bytes to the slot.
    fn post(&self, url: &str, mime: &str, data: &[u8]) -> R<()>;
    /// Send a message with uploaded attachments (`{type, id, name, mimeType, sizeBytes}`).
    fn send_attachments(&self, thread_id: &str, message: &str, attachments: &[Value]) -> R<()>;
    /// Send a plain message; `env` is `None` for this machine's threads (no `environmentId`).
    fn send_text(&self, env: Option<&str>, thread_id: &str, message: &str) -> R<()>;
    /// Start a thread: `t3_thread_launch` with these arguments. Returns T3's answer.
    fn launch(&self, args: &Value) -> R<t3code_nvim_model::Obj>;
}

/// [`Uploads`] over a [`T3Api`] plus plain HTTP for the bytes.
pub struct T3Uploads<A: T3Api> {
    /// The MCP client.
    pub api: A,
    /// The server's origin, for slots given as `relativeUrl`.
    pub origin: String,
    /// The bearer token for the upload POST.
    pub token: String,
}

impl<A: T3Api> Uploads for T3Uploads<A> {
    fn prepare_upload(&self, kind: &str, name: &str, mime: &str, size: usize) -> R<PreparedUpload> {
        let up = self.api.tool(
            "t3_attachment_prepare_upload",
            json!({"upload": {"type": kind, "name": name, "mimeType": mime, "sizeBytes": size}}),
        )?;
        let url = match up.s("uploadUrl") {
            Some(u) => u.to_string(),
            None => self.origin.trim_end_matches('/').to_string() + up.st("relativeUrl"),
        };
        Ok(PreparedUpload { attachment_id: up.st("attachmentId").to_string(), url })
    }

    fn post(&self, url: &str, mime: &str, data: &[u8]) -> R<()> {
        ureq::post(url)
            .timeout(Duration::from_secs(60))
            .set("Content-Type", mime)
            .set("Authorization", &format!("Bearer {}", self.token))
            .send_bytes(data)
            .map(|_| ())
            .map_err(|e| T3Error::Transport(e.to_string()))
    }

    fn send_attachments(&self, thread_id: &str, message: &str, attachments: &[Value]) -> R<()> {
        self.api
            .tool(
                "t3_thread_send_attachments",
                json!({"threadId": thread_id, "message": message, "attachments": attachments}),
            )
            .map(|_| ())
    }

    fn send_text(&self, env: Option<&str>, thread_id: &str, message: &str) -> R<()> {
        self.api
            .tool(
                "t3_thread_send",
                json!({"environmentId": env, "threadId": thread_id, "message": message, "mode": "auto"}),
            )
            .map(|_| ())
    }

    fn launch(&self, args: &Value) -> R<t3code_nvim_model::Obj> {
        // worktrees can take a while
        self.api.call("t3_thread_launch", args.clone(), Duration::from_secs(120))
    }
}

//! Ops: the hub's side effects outside MCP, each on its own thread (they are rare and slow:
//! uploads, SSH copies, image fetches, a browser sign-in).
use crate::pool::error_info;
use crate::runtime::Msg;
use crate::{DaemonConfig, Factory};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;
use t3z_hub::{Corr, ErrorInfo, Op};
use t3z_mcp::{T3Error, R};
use t3z_ops::{expand_user, send_with_files, FileSpec, ImageMap, RemoteFiles, SendCtx, SshRemoteFiles, T3Uploads};
use t3z_proto::{ErrorKind, FileRef};

/// How long the runtime waits for an op before answering "timed out" itself.
pub(crate) fn op_timeout(op: &Op) -> Duration {
    match op {
        Op::SendWithFiles { .. } => Duration::from_secs(300),
        Op::FetchImage { .. } => Duration::from_secs(120),
        Op::Login => Duration::from_secs(900),
    }
}

/// What every op needs.
#[derive(Clone)]
pub(crate) struct OpsCtx {
    pub cfg: Arc<DaemonConfig>,
    pub factory: Arc<Factory>,
    pub results: Sender<Msg>,
    /// Re-read the environments now (after a sign-in).
    pub envs_nudge: Sender<()>,
    pub remote: Arc<dyn RemoteFiles>,
}

impl OpsCtx {
    pub fn new(cfg: Arc<DaemonConfig>, factory: Arc<Factory>, results: Sender<Msg>, envs_nudge: Sender<()>) -> OpsCtx {
        let remote = Arc::new(SshRemoteFiles::new(cfg.cache_dir.clone()));
        OpsCtx { cfg, factory, results, envs_nudge, remote }
    }

    /// Run an op in the background; its result comes back as [`Msg::OpsResult`].
    pub fn start(&self, corr: Corr, op: Op) {
        // an image already in the cache needs no thread
        if let Op::FetchImage { local, .. } = &op {
            if Path::new(local).is_file() {
                let _ = self.results.send(Msg::OpsResult { corr, result: Ok(local.clone()), files: vec![] });
                return;
            }
        }
        let ctx = self.clone();
        let spawned = std::thread::Builder::new().name(format!("t3z-op-{corr}")).spawn(move || {
            let (result, files) = ctx.run(corr, op);
            let _ = ctx.results.send(Msg::OpsResult { corr, result, files });
        });
        if let Err(e) = spawned {
            let result = Err(ErrorInfo::new(ErrorKind::Transport, format!("could not start the op: {e}")));
            let _ = self.results.send(Msg::OpsResult { corr, result, files: vec![] });
        }
    }

    fn run(&self, corr: Corr, op: Op) -> (Result<String, ErrorInfo>, Vec<String>) {
        match op {
            Op::SendWithFiles { env, thread_id, text, files } => match self.send(&env, &thread_id, &text, &files) {
                Ok((note, paths)) => (Ok(note), paths),
                Err(e) => (Err(error_info(&e)), vec![]),
            },
            Op::FetchImage { env, remote, local } => {
                let host = t3z_ops::ssh_host(&env, &self.cfg.hosts_file);
                let r = self.remote.fetch(&host, &remote, Path::new(&local), t3z_ops::MAX_FETCH);
                (r.map(|()| local).map_err(|e| error_info(&e)), vec![])
            }
            Op::Login => (self.login(corr).map_err(|e| error_info(&e)), vec![]),
        }
    }

    /// `send_with_files`, after spooling inline bytes. Returns the note and the local paths.
    fn send(&self, env: &t3z_model::Env, thread_id: &str, text: &str, files: &[FileRef]) -> R<(String, Vec<String>)> {
        let mut specs = vec![];
        for f in files {
            specs.push(match f {
                FileRef::Path { path, name } => FileSpec { path: expand_user(path).to_string_lossy().into_owned(), name: name.clone() },
                FileRef::Data { data_b64, name } => {
                    let p = spool(&self.cfg.spool_dir, name, data_b64)?;
                    FileSpec { path: p.to_string_lossy().into_owned(), name: Some(name.clone()) }
                }
            });
        }
        let api = self.factory.client()?;
        let uploads = T3Uploads { origin: api.origin().to_string(), token: api.token.clone(), api };
        let images = ImageMap::new(self.cfg.images_file());
        let ctx = SendCtx {
            env,
            thread_id,
            uploads: &uploads,
            remote: self.remote.as_ref(),
            images: &images,
            hosts_file: &self.cfg.hosts_file,
        };
        let note = send_with_files(&ctx, text, &specs)?;
        // the image map changed: the hub's copy should follow at once
        let _ = self.results.send(Msg::ImageMap(crate::store::image_map(&self.cfg.images_file())));
        Ok((note, specs.into_iter().map(|s| s.path).collect()))
    }

    /// T3's OAuth: the URL goes out as a note, the token is saved, the environments reread.
    fn login(&self, corr: Corr) -> R<String> {
        let origin = self.factory.origin()?;
        let results = self.results.clone();
        let tok = t3z_mcp::login_flow(&origin, t3z_mcp::login::LOGIN_WAIT, move |url| {
            let msg = format!("Approve t3z in T3 (choose Full access so it can message full-access threads): {url}");
            let _ = results.send(Msg::OpsNote { corr, msg });
        })?;
        self.factory.save_token(&tok)?;
        let _ = self.envs_nudge.send(());
        Ok(format!("signed in; token saved to {}", self.cfg.token_file.display()))
    }
}

/// Write an inline attachment to `dir` (created mode 700) as a fresh file of mode 600.
pub fn spool(dir: &Path, name: &str, data_b64: &str) -> R<PathBuf> {
    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD
        .decode(data_b64.trim())
        .map_err(|e| T3Error::Local(format!("{name}: bad base64: {e}")))?;
    let local = |e: std::io::Error| T3Error::Local(format!("spooling {name}: {e}"));
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(local)?;
    let path = dir.join(format!("{}-{}", t3z_model::text::take(&t3z_ops::proc::random_hex(), 12), safe_name(name)));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).map_err(local)?;
    f.write_all(&data).map_err(local)?;
    Ok(path)
}

/// A file name safe to use as-is: path separators and odd characters become `_`.
fn safe_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() || "._-".contains(c) { c } else { '_' })
        .take(80)
        .collect();
    let s = s.trim_start_matches('.').to_string();
    if s.is_empty() {
        "file".into()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spooled_files_are_private_and_named_safely() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("spool");
        let p = spool(&dir, "../../etc/pass wd.png", "aGVsbG8=").unwrap();
        assert_eq!(p.parent().unwrap(), dir);
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with("_etc_pass_wd.png") && !name.contains('/'), "{name}");
        assert_eq!(std::fs::read(&p).unwrap(), b"hello");
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(spool(&dir, "x", "not base64!").is_err());
    }
}

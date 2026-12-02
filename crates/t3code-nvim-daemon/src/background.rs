//! Background readers that feed the hub: the environment list, and the image map and T3's
//! settings (polled by mtime). Each stops when its stop channel's sender is dropped.
use crate::runtime::Msg;
use crate::term::Terminals;
use crate::{store, DaemonConfig, Factory};
use serde_json::Value;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;
use t3code_nvim_mcp::T3ApiExt;
use t3code_nvim_model::Env;

/// Sleep up to `d`; `false` when told to stop. A message (a nudge) ends the wait early.
fn wait(rx: &Receiver<()>, d: Duration) -> bool {
    !matches!(rx.recv_timeout(d), Err(RecvTimeoutError::Disconnected))
}

/// Read the environments (`t3_environment_links`) now, then every `every`, and again whenever
/// nudged (after a sign-in); failures retry with backoff. The hub hears of the list only when
/// it changes.
pub(crate) fn env_loader(factory: Arc<Factory>, tx: Sender<Msg>, nudge: Receiver<()>, every: Duration) {
    let mut last: Option<Vec<Env>> = None;
    let mut last_err = String::new();
    let mut backoff = Duration::from_secs(1);
    let mut pause = Duration::ZERO;
    while wait(&nudge, pause) {
        match factory.client().and_then(|c| c.environments()) {
            Ok((_, envs)) => {
                last_err.clear();
                backoff = Duration::from_secs(1);
                pause = every;
                if last.as_ref() != Some(&envs) {
                    crate::log!(
                        "environments: {}",
                        envs.iter().map(|e| e.label.as_str()).collect::<Vec<_>>().join(", ")
                    );
                    last = Some(envs.clone());
                    if tx.send(Msg::Envs(envs)).is_err() {
                        return;
                    }
                }
            }
            Err(e) => {
                if e.msg() != last_err {
                    crate::log!("reading the environments: {e}");
                    last_err = e.msg().to_string();
                }
                // the hub tells the user once per distinct failure, and unblocks waiting requests
                if tx.send(Msg::EnvsFailed(crate::pool::error_info(&e))).is_err() {
                    return;
                }
                last = None; // the next list goes out even if unchanged: it clears the failure
                pause = backoff;
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
        }
    }
}

/// Send the image map and the settings now, then whenever their files change. The image map
/// is also re-filtered now and then, since a deleted image doesn't touch the map's file.
///
/// Also watches the socket file (inode `socket_ino`): when it is gone or another one took its
/// place, twice in a row, nobody can reach this daemon any more and it should stop.
///
/// And the terminal session files: the threads that have a session go to the hub at start
/// and whenever that directory changes.
pub(crate) fn file_watcher(
    cfg: Arc<DaemonConfig>,
    tx: Sender<Msg>,
    stop: Receiver<()>,
    socket_ino: Option<u64>,
    terms: Arc<dyn Terminals>,
) {
    use std::os::unix::fs::MetadataExt;
    let mut lost = 0;
    let (images, settings) = (cfg.images_file(), cfg.t3_settings.clone());
    let (mut img_stamp, mut set_stamp) = (None, None);
    let (mut img_last, mut set_last): (Option<Value>, Option<Value>) = (None, None);
    let mut n: u64 = 0;
    let registry = terms.registry();
    let (mut reg_stamp, mut reg_last): (Option<_>, Option<Vec<t3code_nvim_model::ThreadKey>>) = (None, None);
    loop {
        let s = registry.as_deref().and_then(store::stamp);
        if reg_last.is_none() || s != reg_stamp || n % 15 == 0 {
            reg_stamp = s;
            let keys = terms.threads();
            if reg_last.as_ref() != Some(&keys) {
                reg_last = Some(keys.clone());
                if tx.send(Msg::TermSessions(keys)).is_err() {
                    return;
                }
            }
        }
        let s = store::stamp(&images);
        if img_last.is_none() || s != img_stamp || n % 15 == 0 {
            img_stamp = s;
            let m = store::image_map(&images);
            if img_last.as_ref() != Some(&m) {
                img_last = Some(m.clone());
                if tx.send(Msg::ImageMap(m)).is_err() {
                    return;
                }
            }
        }
        let s = store::stamp(&settings);
        if set_last.is_none() || s != set_stamp {
            set_stamp = s;
            let v = store::settings(&settings);
            if set_last.as_ref() != Some(&v) {
                set_last = Some(v.clone());
                if tx.send(Msg::Settings(v)).is_err() {
                    return;
                }
            }
        }
        if let Some(ino) = socket_ino {
            let here = std::fs::metadata(&cfg.socket).map(|m| m.ino()).ok();
            lost = if here == Some(ino) { 0 } else { lost + 1 };
            if lost == 2 && tx.send(Msg::SocketLost).is_err() {
                return;
            }
        }
        n += 1;
        if !wait(&stop, cfg.watch_every) {
            return;
        }
    }
}

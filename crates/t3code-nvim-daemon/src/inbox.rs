//! Where the hub's inbox and lifecycle effects go.
//!
//! The inbox is a `t3code_nvim_inbox::Inbox`, picked by `inbox = [...]` in `~/.config/t3code-nvim/t3code-nvim.toml`
//! (default `["zellij"]`: the Zellij inbox, which stays idle until a `main` or `inbox` client
//! in a Zellij session is connected; `[]` for none). Every effect is also logged ([`Logged`]),
//! which the end-to-end tests read. Lifecycle decisions go to a [`LifecycleSink`]: the
//! terminal host's (`crate::term::TermSink`) in a real daemon, [`NullInbox`] (logging only)
//! in tests.
use crate::DaemonConfig;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use t3code_nvim_inbox::{Attention, EventSink, Inbox, InboxCaps, InboxContext, InboxEntry, Kind, MultiInbox};
use t3code_nvim_inbox_zellij::{ZellijInbox, ZellijOpts};
use t3code_nvim_lifecycle::Action;
use t3code_nvim_model::ThreadKey;

/// Carries out lifecycle decisions for resources the hub doesn't own (terminal sessions:
/// `crate::term::TermSink`).
pub trait LifecycleSink: Send {
    /// Apply the decisions for a thread.
    fn apply(&mut self, key: &ThreadKey, actions: &[Action]);
}

/// No inbox and no terminal host: every effect is logged and dropped.
#[derive(Clone, Copy, Debug, Default)]
pub struct NullInbox;

impl LifecycleSink for NullInbox {
    fn apply(&mut self, key: &ThreadKey, actions: &[Action]) {
        crate::log!("lifecycle {key} {actions:?}");
    }
}

/// Logs each call, then hands it on.
pub struct Logged(pub Box<dyn Inbox>);

impl Inbox for Logged {
    fn start(&mut self, events: EventSink) {
        self.0.start(events);
    }
    fn context(&mut self, ctx: &InboxContext) {
        crate::log!(
            "inbox context session={:?} main={:?} home={:?} panes={}",
            ctx.session,
            ctx.main_pane,
            ctx.home_pane,
            ctx.panes.len()
        );
        self.0.context(ctx);
    }
    fn track(&mut self, key: &ThreadKey, entry: &InboxEntry) {
        crate::log!("inbox track {key} {:?} {}", entry.title, entry.state.as_str());
        self.0.track(key, entry);
    }
    fn update(&mut self, key: &ThreadKey, entry: &InboxEntry) {
        crate::log!("inbox update {key} {:?} {}", entry.title, entry.state.as_str());
        self.0.update(key, entry);
    }
    fn signal(&mut self, key: &ThreadKey, attention: &Attention) {
        crate::log!("inbox signal {key} {attention:?}");
        self.0.signal(key, attention);
    }
    fn seen(&mut self, key: &ThreadKey) {
        crate::log!("inbox seen {key}");
        self.0.seen(key);
    }
    fn retire(&mut self, key: &ThreadKey) {
        crate::log!("inbox retire {key}");
        self.0.retire(key);
    }
    fn caps(&self) -> InboxCaps {
        self.0.caps()
    }
}

/// `t3code-nvim.toml`'s `inbox` list, if it sets one. A missing file means the default; a broken one
/// is logged and means the default too.
pub fn configured_inboxes(file: &Path) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(file).ok()?;
    match text.parse::<toml::Table>() {
        Ok(t) => match t.get("inbox") {
            None => None,
            Some(toml::Value::Array(a)) => Some(a.iter().filter_map(|v| v.as_str().map(String::from)).collect()),
            Some(toml::Value::String(s)) => Some(vec![s.clone()]),
            Some(other) => {
                crate::log!("{}: inbox should be a list of names, not {}", file.display(), other.type_str());
                None
            }
        },
        Err(e) => {
            crate::log!("{}: {e}", file.display());
            None
        }
    }
}

/// The notifier pane command: this executable (or its replacement), `notify-pane`, and the
/// socket, so the pane finds this daemon whatever its environment says.
fn notify_cmd(socket: &Path) -> Vec<OsString> {
    let exe = crate::client::daemon_program().unwrap_or_else(|_| PathBuf::from("t3code-nvim"));
    vec![exe.into(), "notify-pane".into(), "--socket".into(), socket.as_os_str().to_owned()]
}

/// The inbox `cfg` asks for, logged.
pub fn build(cfg: &DaemonConfig) -> Box<dyn Inbox> {
    let names = configured_inboxes(&cfg.config_file);
    let (kinds, unknown) = t3code_nvim_inbox::kinds(names.as_deref());
    for u in unknown {
        crate::log!("{}: unknown inbox {u:?} (known: zellij)", cfg.config_file.display());
    }
    let mut inboxes: Vec<Box<dyn Inbox>> = vec![];
    for k in kinds {
        match k {
            Kind::Zellij => {
                let mut o = ZellijOpts::new(notify_cmd(&cfg.socket));
                o.log = Arc::new(|m| crate::log!("{m}"));
                inboxes.push(Box::new(ZellijInbox::new(o)));
            }
            Kind::Null => {}
        }
    }
    crate::log!("inbox: {}", if inboxes.is_empty() { "none" } else { "zellij" });
    Box::new(Logged(Box::new(MultiInbox::new(inboxes))))
}

/// Only logging (tests).
pub fn logged_null() -> Box<dyn Inbox> {
    Box::new(Logged(Box::new(t3code_nvim_inbox::NullInbox)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_inbox_list() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("t3code-nvim.toml");
        assert_eq!(configured_inboxes(&f), None, "no file");
        std::fs::write(&f, "inbox = [\"zellij\", \"desktop\"]\n").unwrap();
        assert_eq!(configured_inboxes(&f), Some(vec!["zellij".to_string(), "desktop".into()]));
        std::fs::write(&f, "inbox = []\n").unwrap();
        assert_eq!(configured_inboxes(&f), Some(vec![]));
        std::fs::write(&f, "inbox = \"zellij\"\n").unwrap();
        assert_eq!(configured_inboxes(&f), Some(vec!["zellij".to_string()]));
        std::fs::write(&f, "[term]\nx = 1\n").unwrap();
        assert_eq!(configured_inboxes(&f), None, "not set");
        std::fs::write(&f, "inbox = [").unwrap();
        assert_eq!(configured_inboxes(&f), None, "broken");
    }
}

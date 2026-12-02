//! t3code-nvim's inbox seam (plan §4): where a thread's attention is shown, and how the user picks it.
//!
//! The hub's signal engine decides **what** to say ([`Attention`]s, from `t3code-nvim-signals`); an
//! [`Inbox`] decides **how**. The daemon drives one through the hub's `Inbox*` effects and
//! feeds what it reports ([`InboxEvent`]) back to the hub. Implementations:
//! - `t3code_nvim_inbox_zellij::ZellijInbox`, a notifier pane per thread in the session's inbox tab;
//! - [`NullInbox`], nothing;
//! - [`MultiInbox`], several at once (`inbox = ["zellij", …]` in `t3code-nvim.toml`).
//!
//! This crate does no IO: it holds the trait, the two trivial implementations and the
//! configuration's names.
use std::sync::Arc;
use t3code_nvim_model::ThreadKey;
pub use t3code_nvim_signals::inbox::{InboxCaps, InboxContext, InboxEntry, InboxEvent};
pub use t3code_nvim_signals::Attention;

/// Where an inbox reports its [`InboxEvent`]s (the daemon's hub channel). It may be called
/// from any thread.
pub type EventSink = Arc<dyn Fn(InboxEvent) + Send + Sync>;

/// Shows threads' attention somewhere. Every call comes from the daemon's hub thread and must
/// not block: an implementation that runs commands hands them to a thread of its own.
pub trait Inbox: Send {
    /// Start reporting events to `events` (called once, before anything else).
    fn start(&mut self, events: EventSink) {
        let _ = events;
    }
    /// Where the inbox lives changed (see [`InboxContext`]).
    fn context(&mut self, ctx: &InboxContext) {
        let _ = ctx;
    }
    /// The thread may need attention (its turn started, it asks, it failed): prepare its entry.
    fn track(&mut self, key: &ThreadKey, entry: &InboxEntry);
    /// A tracked thread's title or state changed.
    fn update(&mut self, key: &ThreadKey, entry: &InboxEntry) {
        let _ = (key, entry);
    }
    /// Raise an attention on the thread's entry. ([`Attention::Clear`]: drop what it shows.)
    fn signal(&mut self, key: &ThreadKey, attention: &Attention);
    /// The user is looking at the thread.
    fn seen(&mut self, key: &ThreadKey);
    /// Remove the thread's entry (settled, archived, gone).
    fn retire(&mut self, key: &ThreadKey);
    /// What it can do.
    fn caps(&self) -> InboxCaps;
}

/// No inbox: everything is dropped.
#[derive(Clone, Copy, Debug, Default)]
pub struct NullInbox;

impl Inbox for NullInbox {
    fn track(&mut self, _: &ThreadKey, _: &InboxEntry) {}
    fn signal(&mut self, _: &ThreadKey, _: &Attention) {}
    fn seen(&mut self, _: &ThreadKey) {}
    fn retire(&mut self, _: &ThreadKey) {}
    fn caps(&self) -> InboxCaps {
        InboxCaps::default()
    }
}

/// Several inboxes at once: every call goes to each, in order; their events all go to the
/// same sink.
#[derive(Default)]
pub struct MultiInbox {
    inboxes: Vec<Box<dyn Inbox>>,
}

impl MultiInbox {
    /// Fan out to these.
    pub fn new(inboxes: Vec<Box<dyn Inbox>>) -> MultiInbox {
        MultiInbox { inboxes }
    }

    /// How many there are.
    pub fn len(&self) -> usize {
        self.inboxes.len()
    }

    /// None at all (a [`NullInbox`] in effect).
    pub fn is_empty(&self) -> bool {
        self.inboxes.is_empty()
    }
}

impl Inbox for MultiInbox {
    fn start(&mut self, events: EventSink) {
        self.inboxes.iter_mut().for_each(|i| i.start(events.clone()));
    }
    fn context(&mut self, ctx: &InboxContext) {
        self.inboxes.iter_mut().for_each(|i| i.context(ctx));
    }
    fn track(&mut self, key: &ThreadKey, entry: &InboxEntry) {
        self.inboxes.iter_mut().for_each(|i| i.track(key, entry));
    }
    fn update(&mut self, key: &ThreadKey, entry: &InboxEntry) {
        self.inboxes.iter_mut().for_each(|i| i.update(key, entry));
    }
    fn signal(&mut self, key: &ThreadKey, attention: &Attention) {
        self.inboxes.iter_mut().for_each(|i| i.signal(key, attention));
    }
    fn seen(&mut self, key: &ThreadKey) {
        self.inboxes.iter_mut().for_each(|i| i.seen(key));
    }
    fn retire(&mut self, key: &ThreadKey) {
        self.inboxes.iter_mut().for_each(|i| i.retire(key));
    }
    /// The union of what they can do.
    fn caps(&self) -> InboxCaps {
        self.inboxes.iter().map(|i| i.caps()).fold(InboxCaps::default(), |a, b| InboxCaps {
            per_thread_entries: a.per_thread_entries || b.per_thread_entries,
            done_needs_duration: a.done_needs_duration || b.done_needs_duration,
            activation: a.activation || b.activation,
        })
    }
}

/// An inbox implementation named in `t3code-nvim.toml`'s `inbox = [...]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `"zellij"`: notifier panes in the session's inbox tab.
    Zellij,
    /// `"null"` / `"none"`: nothing (the same as an empty list).
    Null,
}

impl Kind {
    /// From its name; `None` for an unknown one.
    pub fn parse(s: &str) -> Option<Kind> {
        match s.trim().to_ascii_lowercase().as_str() {
            "zellij" => Some(Kind::Zellij),
            "null" | "none" => Some(Kind::Null),
            _ => None,
        }
    }
}

/// The inboxes to run, from the configured names (`None`: not configured, the default
/// `["zellij"]`). Unknown names are returned separately, for a warning.
pub fn kinds(names: Option<&[String]>) -> (Vec<Kind>, Vec<String>) {
    let Some(names) = names else { return (vec![Kind::Zellij], vec![]) };
    let mut out = vec![];
    let mut unknown = vec![];
    for n in names {
        match Kind::parse(n) {
            Some(Kind::Null) => {}
            Some(k) if !out.contains(&k) => out.push(k),
            Some(_) => {}
            None => unknown.push(n.clone()),
        }
    }
    (out, unknown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Records calls as strings.
    struct Rec(Arc<Mutex<Vec<String>>>, &'static str);

    impl Inbox for Rec {
        fn start(&mut self, events: EventSink) {
            events(InboxEvent::Visibility { pane_id: 1, active: true });
            self.0.lock().unwrap().push(format!("{} start", self.1));
        }
        fn context(&mut self, ctx: &InboxContext) {
            self.0.lock().unwrap().push(format!("{} context {:?}", self.1, ctx.session));
        }
        fn track(&mut self, key: &ThreadKey, e: &InboxEntry) {
            self.0.lock().unwrap().push(format!("{} track {key} {}", self.1, e.title));
        }
        fn signal(&mut self, key: &ThreadKey, a: &Attention) {
            self.0.lock().unwrap().push(format!("{} signal {key} {a:?}", self.1));
        }
        fn seen(&mut self, key: &ThreadKey) {
            self.0.lock().unwrap().push(format!("{} seen {key}", self.1));
        }
        fn retire(&mut self, key: &ThreadKey) {
            self.0.lock().unwrap().push(format!("{} retire {key}", self.1));
        }
        fn caps(&self) -> InboxCaps {
            InboxCaps { per_thread_entries: self.1 == "a", activation: self.1 == "b", ..Default::default() }
        }
    }

    #[test]
    fn multi_fans_out_in_order() {
        let log = Arc::new(Mutex::new(vec![]));
        let mut m = MultiInbox::new(vec![Box::new(Rec(log.clone(), "a")), Box::new(Rec(log.clone(), "b"))]);
        let events = Arc::new(Mutex::new(vec![]));
        let ev2 = events.clone();
        m.start(Arc::new(move |e| ev2.lock().unwrap().push(e)));
        let k = ThreadKey::new("e", "t").unwrap();
        let entry =
            InboxEntry { title: "x".into(), state: t3code_nvim_model::State::Running, machine: None, tag: k.tag() };
        m.context(&InboxContext { session: Some("s".into()), ..Default::default() });
        m.track(&k, &entry);
        m.update(&k, &entry); // the default: nothing
        m.signal(&k, &Attention::Clear);
        m.seen(&k);
        m.retire(&k);
        assert_eq!(
            *log.lock().unwrap(),
            [
                "a start",
                "b start",
                "a context Some(\"s\")",
                "b context Some(\"s\")",
                "a track e:t x",
                "b track e:t x",
                "a signal e:t Clear",
                "b signal e:t Clear",
                "a seen e:t",
                "b seen e:t",
                "a retire e:t",
                "b retire e:t"
            ]
        );
        assert_eq!(events.lock().unwrap().len(), 2, "both report to the one sink");
        let c = m.caps();
        assert!(c.per_thread_entries && c.activation && !c.done_needs_duration);
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn null_does_nothing() {
        let mut n = NullInbox;
        let k = ThreadKey::new("e", "t").unwrap();
        n.signal(&k, &Attention::Bell);
        assert_eq!(n.caps(), InboxCaps::default());
        assert!(MultiInbox::default().is_empty());
    }

    #[test]
    fn configured_kinds() {
        assert_eq!(kinds(None), (vec![Kind::Zellij], vec![]));
        assert_eq!(kinds(Some(&[])), (vec![], vec![]));
        let names = ["Zellij".to_string(), "zellij".into(), "none".into(), "desktop".into()];
        assert_eq!(kinds(Some(&names)), (vec![Kind::Zellij], vec!["desktop".to_string()]));
    }
}

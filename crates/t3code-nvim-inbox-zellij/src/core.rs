//! The Zellij inbox's brain, pure: [`Core::handle`] takes an [`Input`] (a call from the hub, a
//! Zellij event, a command's result, a tick) at a time in milliseconds and returns the
//! [`Action`]s to carry out. No IO, no clock.
//!
//! **Bookkeeping.** One [`Slot`] per tracked thread: its notifier pane (once `zellij run`
//! answered, or as the `pane` client's hello names it, rev 3 C5), the entry it shows and when
//! it was last seen. The hello wins: when the context names other panes for a thread than the
//! one we hold, the first named is kept and every other one is closed (a pane re-adopted after
//! a restart beats a new one made meanwhile).
//!
//! **Jumps (facts 5, 6).** `pane_focused` events are debounced: the last one within
//! [`Config::debounce`] of the first counts, since after `go-to-next-attention` the first one
//! names the tab's previously focused pane. If it is a notifier pane and the focus looks like a
//! jump (several focus events in the window, or the pane shows an attention: a jump only lands
//! on those), its thread is [`InboxEvent::Activated`] and focus bounces to the inbox home pane,
//! then to the main Neovim: that clears only the jumped entry and leaves the inbox tab's focus
//! on its home pane. Opening the inbox tab by hand focuses its last focused pane (often the
//! newest notifier) with a single event: on a quiet entry that is no jump.
//!
//! **Output.** Notifier panes and the home pane redraw their text; Zellij would count that as
//! new output. Each is set to ignore output once (`ignore-pane-output` toggles: new panes,
//! and panes `list-panes` shows not ignoring yet). A `list-panes` also tells which re-adopted
//! entries still show an attention.
//!
//! **Seen.** The hub says when the user looks at a thread (`seen`, or a `Clear` signal):
//! `mark-pane-seen` clears its entry. The core also tells the hub which viewer panes (Neovims)
//! are in a tab some client shows ([`InboxEvent::Visibility`]): a chat focused in a tab nobody
//! looks at isn't seen.
//!
//! **Room.** At most [`Config::cap`] panes: making one more retires the one seen longest ago
//! (entries with nothing to show before those still asking). Entries seen and quiet for
//! [`Config::idle_retire`] are retired too, unless their thread is busy. Either way the hub
//! hears [`InboxEvent::PaneGone`], so a new turn makes a new pane.
//!
//! **Orphans.** Once per start, a little after the session is first known, the inbox tab's
//! panes are listed: `[tag]`-titled ones nobody claimed are closed.
use crate::events::{ClientId, PaneInfo, ZEvent};
use crate::name::{pane_name, pane_tag};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use t3code_nvim_model::{State, ThreadKey};
use t3code_nvim_signals::inbox::{InboxContext, InboxEntry, InboxEvent, READOPT_GRACE_SECS};
use t3code_nvim_signals::Attention;

/// Milliseconds on the caller's monotonic clock.
pub type Ms = u64;

/// Tunables.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// How long focus events are gathered before the last one counts.
    pub debounce: Ms,
    /// The most notifier panes at once.
    pub cap: usize,
    /// Seen, quiet entries go after this long.
    pub idle_retire: Ms,
    /// How long after the session is first known the orphan check runs (reconnecting panes
    /// get this long to say hello): longer than the hub's re-adoption grace.
    pub orphan_grace: Ms,
}

impl Default for Config {
    /// 120 ms, 40 panes, 30 min, the re-adoption grace plus 5 s.
    fn default() -> Self {
        let orphan_grace = (READOPT_GRACE_SECS as Ms + 5) * 1000;
        Config { debounce: 120, cap: 40, idle_retire: 30 * 60 * 1000, orphan_grace }
    }
}

/// Something for the core to take in.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    /// The hub's view of where the inbox lives.
    Context(InboxContext),
    /// `Inbox::track`.
    Track(ThreadKey, InboxEntry),
    /// `Inbox::update`.
    Update(ThreadKey, InboxEntry),
    /// `Inbox::signal`.
    Signal(ThreadKey, Attention),
    /// `Inbox::seen`.
    Seen(ThreadKey),
    /// `Inbox::retire`.
    Retire(ThreadKey),
    /// A [`Action::Spawn`] finished: the new pane, or `None` when `zellij run` failed.
    Spawned(ThreadKey, Option<u32>),
    /// From the `zellij events` stream.
    Event(ZEvent),
    /// The events stream ended (it is restarted): what it told us may be stale.
    StreamLost,
    /// A [`Action::ListPanes`] answer (`None`: it failed).
    Panes(Option<Vec<PaneInfo>>),
    /// Time passed (see [`Core::next_wake`]).
    Tick,
}

/// Something to do in Zellij (always `--session <the session>`), or to report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// The session to address changed (`None`: none, stop the events stream).
    Session(Option<String>),
    /// `zellij run --stacked --tab-id <tab> --no-focus --close-on-exit --name <name> --
    /// <t3code-nvim> notify-pane <key>`, answered with [`Input::Spawned`].
    Spawn {
        /// The thread.
        key: ThreadKey,
        /// The inbox tab.
        tab: u32,
        /// The pane's title.
        name: String,
    },
    /// `rename-pane -p <pane> <name>`.
    Rename {
        /// The pane.
        pane: u32,
        /// Its new title.
        name: String,
    },
    /// `mark-pane-seen -p <pane>`.
    MarkSeen(u32),
    /// `focus-pane-id <pane>`.
    Focus(u32),
    /// `close-pane -p <pane>`.
    Close(u32),
    /// `ignore-pane-output -p <pane>` (a toggle: only for panes known not to ignore yet).
    IgnoreOutput(u32),
    /// `list-panes -a -j`, answered with [`Input::Panes`].
    ListPanes,
    /// Tell the hub.
    Emit(InboxEvent),
}

/// One tracked thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Slot {
    /// What it shows (unknown for a re-adopted pane until the hub sends an update).
    pub entry: Option<InboxEntry>,
    /// Its notifier pane.
    pub pane: Option<u32>,
    /// A `zellij run` for it is under way.
    pub spawning: bool,
    /// It was retired while its pane was being made (closed when `zellij run` answers).
    pub retired: bool,
    /// The title last given to its pane.
    pub named: Option<String>,
    /// It shows something the user hasn't seen.
    pub alert: bool,
    /// When the user last saw it.
    pub seen_at: Option<Ms>,
    /// When it last changed.
    pub active_at: Ms,
}

/// The Zellij inbox's state. See the module docs.
#[derive(Debug, Default)]
pub struct Core {
    cfg: Config,
    now: Ms,
    ctx: InboxContext,
    slots: BTreeMap<ThreadKey, Slot>,
    /// Panes we closed (their `pane_closed` is ours, not the user's).
    closing: BTreeSet<u32>,
    /// Each client's tab, from the events stream.
    clients: HashMap<ClientId, Option<u32>>,
    /// Each pane's tab, as far as known.
    pane_tab: HashMap<u32, u32>,
    /// The stream described the session (`initial_state`).
    synced: bool,
    /// The visibility last reported per viewer pane.
    visible: HashMap<u32, bool>,
    /// A focus being debounced: the last pane, when the window closes, how many events.
    focus: Option<(Option<u32>, Ms, u32)>,
    /// Panes set to ignore output (by us, or found so).
    ignoring: BTreeSet<u32>,
    /// `list-panes` asked for and not answered yet, in order: `true` for the orphan check.
    lists: std::collections::VecDeque<bool>,
    /// The session's panes were listed since it became known.
    listed: bool,
    /// When the orphan check is due (`None`: done, or the session not known yet).
    orphan_at: Option<Ms>,
    orphans_checked: bool,
    out: Vec<Action>,
}

fn busy(s: State) -> bool {
    matches!(s, State::Running | State::Waiting | State::NeedsYou | State::Limited)
}

impl Core {
    /// A core with no session yet.
    pub fn new(cfg: Config) -> Core {
        Core { cfg, ..Default::default() }
    }

    /// Take one input at `now` (never going backwards); returns what to do, in order.
    pub fn handle(&mut self, now: Ms, input: Input) -> Vec<Action> {
        self.now = self.now.max(now);
        match input {
            Input::Context(c) => self.context(c),
            Input::Track(k, e) => self.track(k, e),
            Input::Update(k, e) => self.update(k, e),
            Input::Signal(k, a) => self.signal(&k, &a),
            Input::Seen(k) => self.seen(&k),
            Input::Retire(k) => self.retire(&k),
            Input::Spawned(k, pane) => self.spawned(k, pane),
            Input::Event(ev) => self.event(ev),
            Input::StreamLost => self.synced = false,
            Input::Panes(p) => self.panes(p),
            Input::Tick => {}
        }
        self.due();
        std::mem::take(&mut self.out)
    }

    /// When to send the next [`Input::Tick`].
    pub fn next_wake(&self) -> Option<Ms> {
        let idle = self.slots.values().filter_map(|s| self.idle_deadline(s)).min();
        [self.focus.map(|f| f.1), self.orphan_at, idle].into_iter().flatten().min()
    }

    /// The tracked threads.
    pub fn slots(&self) -> &BTreeMap<ThreadKey, Slot> {
        &self.slots
    }

    /// The thread a notifier pane belongs to.
    pub fn key_of(&self, pane: u32) -> Option<&ThreadKey> {
        self.slots.iter().find(|(_, s)| s.pane == Some(pane)).map(|(k, _)| k)
    }

    /// The session addressed.
    pub fn session(&self) -> Option<&str> {
        self.ctx.session.as_deref()
    }

    /// The inbox tab: the home pane's.
    pub fn inbox_tab(&self) -> Option<u32> {
        self.ctx.home_pane.and_then(|h| self.pane_tab.get(&h).copied())
    }

    // ── the hub's calls ─────────────────────────────────────────────────────

    fn context(&mut self, c: InboxContext) {
        if c.session != self.ctx.session {
            if c.session.is_some() && self.ctx.session.is_some() {
                // another session: what we knew lives in the old one
                for (k, s) in std::mem::take(&mut self.slots) {
                    if s.pane.is_some() || s.spawning {
                        self.out.push(Action::Emit(InboxEvent::PaneGone(k)));
                    }
                }
                self.closing.clear();
            }
            if c.session.is_some() || self.ctx.session.is_some() {
                self.clients.clear();
                self.pane_tab.clear();
                self.visible.clear();
                self.synced = false;
                self.focus = None;
                self.listed = false;
                self.ignoring.clear();
            }
            self.out.push(Action::Session(c.session.clone()));
            if c.session.is_some() && !self.orphans_checked && self.orphan_at.is_none() {
                self.orphan_at = Some(self.now + self.cfg.orphan_grace);
            }
        }
        self.ctx = c;
        self.adopt();
        self.visibility();
        self.spawn_waiting();
    }

    /// Take the hellos' panes as the threads' entries; close duplicates.
    fn adopt(&mut self) {
        let panes = self.ctx.panes.clone();
        for (key, list) in panes {
            let Some(&first) = list.first() else { continue };
            let now = self.now;
            let slot = self.slots.entry(key.clone()).or_insert_with(|| Slot { active_at: now, ..Default::default() });
            let mut extra: Vec<u32> = list[1..].to_vec();
            if let Some(old) = slot.pane.filter(|p| *p != first) {
                extra.push(old);
            }
            if slot.pane != Some(first) {
                slot.pane = Some(first);
                slot.named = None;
                self.unclaim(&key, first);
                if !self.ignoring.contains(&first) {
                    // a pane made before (a restart): is it ignoring output, does it still ask?
                    self.list(false);
                }
            }
            for p in extra {
                if self.closing.insert(p) {
                    self.out.push(Action::Close(p));
                }
            }
            self.rename(&key);
        }
    }

    fn track(&mut self, key: ThreadKey, entry: InboxEntry) {
        let now = self.now;
        let slot = self.slots.entry(key.clone()).or_insert_with(|| Slot { active_at: now, ..Default::default() });
        slot.entry = Some(entry);
        slot.active_at = now;
        slot.retired = false;
        if slot.pane.is_some() {
            self.rename(&key);
        } else {
            self.spawn_waiting();
        }
    }

    fn update(&mut self, key: ThreadKey, entry: InboxEntry) {
        let Some(slot) = self.slots.get_mut(&key) else { return };
        slot.entry = Some(entry);
        self.rename(&key);
    }

    fn signal(&mut self, key: &ThreadKey, a: &Attention) {
        let now = self.now;
        let Some(slot) = self.slots.get_mut(key) else { return };
        slot.active_at = now;
        match a {
            Attention::Clear => {
                slot.alert = false;
                slot.seen_at = Some(now);
                if let Some(p) = slot.pane {
                    self.out.push(Action::MarkSeen(p));
                }
            }
            Attention::NeedsYou { .. } | Attention::TurnEnd { .. } => slot.alert = true,
            Attention::TurnStart { .. } | Attention::Bell => {}
        }
    }

    fn seen(&mut self, key: &ThreadKey) {
        let now = self.now;
        let Some(slot) = self.slots.get_mut(key) else { return };
        slot.alert = false;
        slot.seen_at = Some(now);
        if let Some(p) = slot.pane {
            self.out.push(Action::MarkSeen(p));
        }
    }

    fn retire(&mut self, key: &ThreadKey) {
        let Some(slot) = self.slots.get(key) else { return };
        if slot.spawning {
            // its pane is closed when `zellij run` answers
            self.slots.get_mut(key).expect("checked").retired = true;
            return;
        }
        let slot = self.slots.remove(key).expect("checked");
        if let Some(p) = slot.pane {
            self.close(p);
        }
    }

    fn close(&mut self, pane: u32) {
        if self.closing.insert(pane) {
            self.out.push(Action::Close(pane));
        }
    }

    // ── panes ───────────────────────────────────────────────────────────────

    /// Start `zellij run` for tracked threads without a pane, once the inbox tab is known.
    fn spawn_waiting(&mut self) {
        let Some(tab) = self.inbox_tab() else { return };
        if self.ctx.session.is_none() {
            return;
        }
        let want: Vec<ThreadKey> = self
            .slots
            .iter()
            .filter(|(_, s)| s.pane.is_none() && !s.spawning && !s.retired && s.entry.is_some())
            .map(|(k, _)| k.clone())
            .collect();
        for key in want {
            if !self.make_room(&key) {
                return; // every pane is still being made: wait for one
            }
            let slot = self.slots.get_mut(&key).expect("listed above");
            let name = pane_name(slot.entry.as_ref().expect("filtered"));
            slot.spawning = true;
            slot.named = Some(name.clone());
            self.out.push(Action::Spawn { key, tab, name });
        }
    }

    /// Below the cap before one more pane: retire the entry seen longest ago. `false`: no room
    /// can be made yet.
    fn make_room(&mut self, for_key: &ThreadKey) -> bool {
        loop {
            let live = self.slots.iter().filter(|(k, s)| *k != for_key && (s.pane.is_some() || s.spawning)).count();
            if live < self.cfg.cap {
                return true;
            }
            // quiet ones first, then by when seen (never seen: when last active)
            let victim = self
                .slots
                .iter()
                .filter(|(k, s)| *k != for_key && s.pane.is_some() && !s.spawning)
                .min_by_key(|(_, s)| (s.alert, s.seen_at.is_none(), s.seen_at.unwrap_or(s.active_at), s.active_at))
                .map(|(k, _)| k.clone());
            let Some(victim) = victim else { return false };
            let slot = self.slots.remove(&victim).expect("found above");
            if let Some(p) = slot.pane {
                self.close(p);
            }
            self.out.push(Action::Emit(InboxEvent::PaneGone(victim)));
        }
    }

    fn spawned(&mut self, key: ThreadKey, pane: Option<u32>) {
        let Some(slot) = self.slots.get_mut(&key) else {
            if let Some(p) = pane {
                self.close(p);
            }
            return;
        };
        slot.spawning = false;
        let retired = slot.retired;
        match pane {
            _ if retired => {
                self.slots.remove(&key);
                if let Some(p) = pane {
                    self.close(p);
                }
            }
            None => {
                // `zellij run` failed: the hub tracks it again on its next turn
                self.slots.remove(&key);
                self.out.push(Action::Emit(InboxEvent::PaneGone(key)));
            }
            Some(p) => match slot.pane {
                // its hello came first (a re-adopted pane): this one is a duplicate
                Some(have) if have != p => self.close(p),
                _ => {
                    slot.pane = Some(p);
                    self.unclaim(&key, p);
                    if self.ignoring.insert(p) {
                        self.out.push(Action::IgnoreOutput(p));
                    }
                    if let Some(tab) = self.inbox_tab() {
                        self.pane_tab.insert(p, tab);
                    }
                    self.rename(&key);
                }
            },
        }
        self.spawn_waiting();
    }

    /// A pane is `key`'s now: no other thread holds it (Zellij reuses no ids, but a confused
    /// hello shouldn't make two threads share one).
    fn unclaim(&mut self, key: &ThreadKey, pane: u32) {
        for (k, s) in self.slots.iter_mut() {
            if k != key && s.pane == Some(pane) {
                s.pane = None;
                s.named = None;
            }
        }
    }

    /// Give a thread's pane its current title, if that changed.
    fn rename(&mut self, key: &ThreadKey) {
        let Some(slot) = self.slots.get_mut(key) else { return };
        let (Some(p), Some(e)) = (slot.pane, slot.entry.as_ref()) else { return };
        let name = pane_name(e);
        if slot.named.as_deref() != Some(name.as_str()) {
            slot.named = Some(name.clone());
            self.out.push(Action::Rename { pane: p, name });
        }
    }

    // ── Zellij's events ─────────────────────────────────────────────────────

    fn event(&mut self, ev: ZEvent) {
        match ev {
            ZEvent::Initial { panes, clients } => {
                self.synced = true;
                self.pane_tab = panes.iter().map(|p| (p.id, p.tab)).collect();
                self.clients = clients.into_iter().map(|(c, tab, _)| (c, tab)).collect();
                // panes we were closing that are already gone
                let alive: BTreeSet<u32> = panes.iter().map(|p| p.id).collect();
                self.closing.retain(|p| alive.contains(p));
                if !self.listed {
                    self.listed = true;
                    self.list(false);
                }
                self.spawn_waiting();
            }
            ZEvent::TabFocused { client, tab } => drop(self.clients.insert(client, Some(tab))),
            ZEvent::PaneFocused { client, pane, tab } => {
                if let Some(t) = tab {
                    self.clients.insert(client, Some(t));
                    if let Some(p) = pane {
                        self.pane_tab.insert(p, t);
                    }
                }
                let (deadline, n) = self.focus.map(|f| (f.1, f.2)).unwrap_or((self.now + self.cfg.debounce, 0));
                self.focus = Some((pane, deadline, n + 1));
            }
            ZEvent::PaneClosed { pane: Some(p) } => {
                self.pane_tab.remove(&p);
                if self.closing.remove(&p) {
                    return;
                }
                if let Some(key) = self.key_of(p).cloned() {
                    self.slots.remove(&key);
                    self.out.push(Action::Emit(InboxEvent::PaneGone(key)));
                }
            }
            ZEvent::PaneClosed { pane: None } => {}
            ZEvent::ClientAttached { client } => drop(self.clients.insert(client, None)),
            ZEvent::ClientDetached { client } => drop(self.clients.remove(&client)),
        }
        self.visibility();
    }

    /// Report viewer panes whose tab became shown or hidden.
    fn visibility(&mut self) {
        if !self.synced {
            return;
        }
        self.visible.retain(|p, _| self.ctx.viewers.contains(p));
        for &v in &self.ctx.viewers {
            let active = match self.pane_tab.get(&v) {
                Some(tab) => self.clients.values().any(|t| *t == Some(*tab)),
                None => true,
            };
            if self.visible.get(&v) != Some(&active) {
                self.visible.insert(v, active);
                self.out.push(Action::Emit(InboxEvent::Visibility { pane_id: v, active }));
            }
        }
    }

    /// Whatever is due: the debounced focus, the orphan check, idle entries.
    fn due(&mut self) {
        if let Some((pane, at, n)) = self.focus {
            if at <= self.now {
                self.focus = None;
                if let Some(key) = pane.and_then(|p| self.key_of(p)).cloned() {
                    // a jump moves focus twice (or lands on an entry that asks); a tab opened
                    // by hand focuses its last pane once
                    if n >= 2 || self.slots[&key].alert {
                        self.activate(key);
                    }
                }
            }
        }
        if self.orphan_at.is_some_and(|t| t <= self.now) && self.ctx.session.is_some() {
            self.orphan_at = None;
            self.orphans_checked = true;
            self.list(true);
        }
        let idle: Vec<ThreadKey> = self
            .slots
            .iter()
            .filter(|(_, s)| self.idle_deadline(s).is_some_and(|t| t <= self.now))
            .map(|(k, _)| k.clone())
            .collect();
        for key in idle {
            let slot = self.slots.remove(&key).expect("listed above");
            if let Some(p) = slot.pane {
                self.close(p);
            }
            self.out.push(Action::Emit(InboxEvent::PaneGone(key)));
        }
    }

    fn idle_deadline(&self, s: &Slot) -> Option<Ms> {
        let seen = s.seen_at?;
        if s.alert || s.pane.is_none() || s.entry.as_ref().is_some_and(|e| busy(e.state)) {
            return None;
        }
        Some(seen.max(s.active_at) + self.cfg.idle_retire)
    }

    /// The user jumped to a thread's entry: tell the hub, bounce home and back to Neovim.
    fn activate(&mut self, key: ThreadKey) {
        let now = self.now;
        if let Some(s) = self.slots.get_mut(&key) {
            s.alert = false;
            s.seen_at = Some(now);
        }
        self.out.push(Action::Emit(InboxEvent::Activated(key)));
        if let Some(h) = self.ctx.home_pane {
            self.out.push(Action::Focus(h));
        }
        if let Some(m) = self.ctx.main_pane {
            self.out.push(Action::Focus(m));
        }
    }

    /// Ask for `list-panes` (`orphans`: the startup check). One plain listing at a time.
    fn list(&mut self, orphans: bool) {
        if !orphans && self.lists.contains(&false) {
            return;
        }
        self.lists.push_back(orphans);
        self.out.push(Action::ListPanes);
    }

    /// A `list-panes` answer: tabs, which entries still ask, which panes still need their
    /// output ignored; on the startup check, orphans too.
    fn panes(&mut self, panes: Option<Vec<PaneInfo>>) {
        let orphans = self.lists.pop_front().unwrap_or(false);
        let Some(panes) = panes else { return };
        for p in &panes {
            self.pane_tab.insert(p.id, p.tab);
            if p.ignore_output == Some(true) {
                self.ignoring.insert(p.id);
            }
            let ours = self.ctx.home_pane == Some(p.id) || self.key_of(p.id).is_some();
            if ours && p.ignore_output == Some(false) && self.ignoring.insert(p.id) {
                self.out.push(Action::IgnoreOutput(p.id));
            }
            if let Some(key) = self.key_of(p.id).cloned() {
                if let Some(s) = self.slots.get_mut(&key) {
                    s.alert = matches!(p.status.as_str(), "NeedsYou" | "Failed" | "Done");
                }
            }
        }
        if orphans {
            self.orphans(&panes);
        }
        self.spawn_waiting();
    }

    /// The startup check: `[tag]` panes in the inbox tab that no thread claims are closed.
    fn orphans(&mut self, panes: &[PaneInfo]) {
        let Some(tab) = self.inbox_tab() else { return };
        let claimed: BTreeSet<u32> = self
            .slots
            .values()
            .filter_map(|s| s.pane)
            .chain(self.ctx.panes.values().flatten().copied())
            .chain(self.ctx.home_pane)
            .chain(self.ctx.main_pane)
            .collect();
        // a pane being made isn't known by id yet: spare its tag
        let spawning: BTreeSet<String> = self
            .slots
            .values()
            .filter(|s| s.spawning)
            .filter_map(|s| s.entry.as_ref().map(|e| e.tag.clone()))
            .collect();
        for p in panes {
            let tag = pane_tag(&p.title);
            if p.tab == tab && tag.is_some_and(|t| !spawning.contains(t)) && !claimed.contains(&p.id) {
                self.close(p.id);
            }
        }
    }
}

#[cfg(test)]
mod tests;

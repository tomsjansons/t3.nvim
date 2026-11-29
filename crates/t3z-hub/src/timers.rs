//! Time: what a [`crate::InputKind::Tick`] does, the next tick to ask for, the idle exit and
//! the baseline's save schedule.
//!
//! **Daemon lifetime (rev 3, C1).** The daemon exits `idle_exit` (10 min) after its last
//! client left. Every greeted connection counts, inbox and pane clients included, so in a `t3`
//! session the inbox home pane keeps it alive for the session's whole life; the rule only
//! bites when no inbox client is connected.
//!
//! **Shutting down.** Once `Shutdown` went out, requests are refused (`transport`, "shutting
//! down"), no polls start and request chains stop; calls in flight still time out.
use crate::io::Effect;
use crate::{dur, Hub};
use chrono::{DateTime, TimeZone, Utc};

/// Timer state.
#[derive(Debug)]
pub(crate) struct Timers {
    /// No clients since then (`None` while some are connected).
    pub idle_since: Option<DateTime<Utc>>,
    /// The last tick asked for.
    pub scheduled: Option<DateTime<Utc>>,
    /// When the baseline was last saved.
    pub persisted_at: Option<DateTime<Utc>>,
    /// `Shutdown` went out.
    pub shutting_down: bool,
}

impl Timers {
    pub fn new(now: DateTime<Utc>) -> Timers {
        Timers { idle_since: Some(now), scheduled: None, persisted_at: None, shutting_down: false }
    }
}

impl<Tz: TimeZone> Hub<Tz> {
    /// Do whatever is due.
    pub(crate) fn tick(&mut self) {
        if self.timers.scheduled.is_some_and(|t| t <= self.now) {
            self.timers.scheduled = None;
        }
        self.expire_calls();
        self.expire_parked();
        if self.timers.shutting_down {
            return;
        }
        self.env_tick();
        self.follow_tick();
        self.readopt_tick();
        if self.persist_due().is_some_and(|t| t <= self.now) {
            self.persist_baseline();
        }
        if self.idle_deadline().is_some_and(|t| t <= self.now) {
            self.shutdown(true);
        }
    }

    /// Persist and stop.
    pub(crate) fn shutdown(&mut self, graceful: bool) {
        if self.timers.shutting_down {
            return;
        }
        self.timers.shutting_down = true;
        self.persist_baseline();
        self.out.push(Effect::Shutdown { graceful });
    }

    fn persist_due(&self) -> Option<DateTime<Utc>> {
        if !self.signals.dirty {
            return None;
        }
        Some(self.timers.persisted_at.map(|t| t + dur(self.cfg.persist_every)).unwrap_or(self.now))
    }

    fn idle_deadline(&self) -> Option<DateTime<Utc>> {
        if self.timers.shutting_down {
            return None;
        }
        self.timers.idle_since.map(|t| t + dur(self.cfg.idle_exit))
    }

    /// Clients count once greeted: a connection that never says hello keeps nothing alive.
    pub(crate) fn update_idle(&mut self) {
        let greeted = self.clients.values().any(|c| c.hello().is_some() && !c.closing);
        match (greeted, self.timers.idle_since) {
            (true, _) => self.timers.idle_since = None,
            (false, None) => self.timers.idle_since = Some(self.now),
            (false, Some(_)) => {}
        }
    }

    /// Ask for the next tick when the earliest deadline moved.
    pub(crate) fn schedule(&mut self) {
        let next = if self.timers.shutting_down {
            self.calls_deadline()
        } else {
            [
                self.env_deadline(),
                self.follow_deadline(),
                self.persist_due(),
                self.idle_deadline(),
                self.calls_deadline(),
                self.parked_deadline(),
                self.readopt_deadline(),
            ]
                .into_iter()
                .flatten()
                .min()
        };
        let Some(at) = next else { return };
        if self.timers.scheduled != Some(at) {
            self.timers.scheduled = Some(at);
            self.out.push(Effect::ScheduleTick { at });
        }
    }
}

//! An invariant-checking wrapper around [`Follower`], shared by the property tests and the fuzz
//! target. It feeds reads through and checks, after each one:
//!
//! - no item id is shown as final ([`Phase::Final`] or [`Phase::AnsweredAsk`]) twice;
//! - the poll cursor never moves past an item this poll last saw unfinished, so the next poll
//!   re-reads it and its final form is not lost;
//! - [`Phase::AnsweredAsk`] only follows an earlier [`Phase::Ask`] of the same id.
use crate::{Follower, Phase, Step, ThreadEvent};
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use t3z_model::{Get, Obj};
use t3z_render::is_final;

/// A broken invariant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Violation {
    /// The item was shown as final twice.
    FinalTwice(String),
    /// The cursor is at or past an unfinished item's position.
    CursorPastOpen {
        /// The cursor.
        cursor: i64,
        /// The unfinished item's position.
        position: i64,
    },
    /// `AnsweredAsk` without an earlier `Ask`.
    AnsweredWithoutAsk(String),
}

/// A [`Follower`] plus what it has shown so far.
#[derive(Debug)]
pub struct Checked {
    /// The follower under test.
    pub f: Follower,
    /// Ids shown as final.
    pub finals: HashSet<String>,
    /// Ids shown as open questions.
    pub asks: HashSet<String>,
    /// Item id → position, for items whose latest sighting was unfinished.
    pub open: HashMap<String, i64>,
}

impl Checked {
    /// Wrap a follower.
    pub fn new(f: Follower) -> Checked {
        Checked { f, finals: HashSet::new(), asks: HashSet::new(), open: HashMap::new() }
    }

    /// [`Follower::start_poll`]. The cursor invariant is checked against what this poll read.
    pub fn start_poll(&mut self) -> crate::ReadRequest {
        self.open.clear();
        self.f.start_poll()
    }

    /// [`Follower::reset`]: everything may be shown again.
    pub fn reset(&mut self) {
        self.open.clear();
        self.finals.clear();
        self.asks.clear();
        self.f.reset();
    }

    /// Feed one read result and check the invariants.
    pub fn feed(&mut self, res: Result<&Obj, ()>, now: DateTime<Utc>) -> Result<Step, Violation> {
        let paged = matches!(self.f.phase, crate::Phase0::Page);
        let step = self.f.on_read(res, now);
        if let (true, Ok(d)) = (paged, res) {
            for it in d.arr("items") {
                let id = it.st("itemId").to_string();
                if is_final(&it) {
                    self.open.remove(&id);
                } else {
                    self.open.insert(id, it.i("position"));
                }
            }
        }
        for e in &step.events {
            if let ThreadEvent::Item { item, phase } = e {
                let id = item.st("itemId").to_string();
                match phase {
                    Phase::Ask => {
                        self.asks.insert(id);
                    }
                    Phase::Final | Phase::AnsweredAsk => {
                        if *phase == Phase::AnsweredAsk && !self.asks.contains(&id) {
                            return Err(Violation::AnsweredWithoutAsk(id));
                        }
                        if !self.finals.insert(id.clone()) {
                            return Err(Violation::FinalTwice(id));
                        }
                    }
                }
            }
        }
        let cursor = self.f.cursor();
        if let Some(&position) = self.open.values().min() {
            if cursor >= position {
                return Err(Violation::CursorPastOpen { cursor, position });
            }
        }
        Ok(step)
    }
}

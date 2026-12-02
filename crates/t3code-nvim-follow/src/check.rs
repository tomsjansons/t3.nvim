//! An invariant-checking wrapper around [`Follower`], shared by the property tests and the fuzz
//! target. It feeds reads through and checks, after each one:
//!
//! - no item id is shown as final ([`Phase::Final`] or [`Phase::AnsweredAsk`]) twice, and none
//!   as an open question ([`Phase::Ask`]) twice;
//! - [`Phase::AnsweredAsk`] only follows an earlier [`Phase::Ask`] of the same id;
//! - the poll cursor never moves past an item this poll last saw unfinished, so the next poll
//!   re-reads it and its final form is not lost;
//! - the cursor only moves back to re-read an unfinished item (to just before one this poll saw
//!   open); a reset and the count probe start it over.
use crate::{Follower, Phase, ReadError, ReadRequest, Step, ThreadEvent};
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use t3code_nvim_model::{Get, Obj};
use t3code_nvim_render::is_final;

/// A broken invariant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Violation {
    /// The item was shown as final twice.
    FinalTwice(String),
    /// The item was shown as an open question twice.
    AskTwice(String),
    /// The cursor is at or past an unfinished item's position.
    CursorPastOpen {
        /// The cursor.
        cursor: i64,
        /// The unfinished item's position.
        position: i64,
    },
    /// The cursor moved back without an unfinished item to re-read there.
    CursorBack {
        /// Before the read.
        from: i64,
        /// After it.
        to: i64,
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
    /// Item id → position, for items whose latest sighting in this poll was unfinished.
    pub open: HashMap<String, i64>,
    /// Every position seen unfinished in this poll.
    open_positions: HashSet<i64>,
    /// The cursor before the next read; `None` right after a reset.
    cursor: Option<i64>,
}

impl Checked {
    /// Wrap a follower.
    pub fn new(f: Follower) -> Checked {
        Checked {
            f,
            finals: HashSet::new(),
            asks: HashSet::new(),
            open: HashMap::new(),
            open_positions: HashSet::new(),
            cursor: None,
        }
    }

    /// [`Follower::start_poll`]. The cursor invariants are checked against what this poll read.
    pub fn start_poll(&mut self) -> ReadRequest {
        self.open.clear();
        self.open_positions.clear();
        self.f.start_poll()
    }

    /// [`Follower::reset`] then [`Follower::start_poll`]: everything may be shown again.
    pub fn reset(&mut self) -> ReadRequest {
        self.finals.clear();
        self.asks.clear();
        self.cursor = None;
        self.f.reset();
        self.start_poll()
    }

    /// Feed the result of `req` and check the invariants.
    pub fn feed(
        &mut self,
        req: ReadRequest,
        res: Result<&Obj, ReadError>,
        now: DateTime<Utc>,
    ) -> Result<Step, Violation> {
        let paged = matches!(self.f.phase, crate::Phase0::Page);
        let step = self.f.on_read(req, res, now);
        if step.next == crate::Next::Stale {
            return Ok(step);
        }
        if let (true, Ok(d)) = (paged, res) {
            for it in d.arr("items") {
                let id = it.st("itemId").to_string();
                if is_final(&it) {
                    self.open.remove(&id);
                } else {
                    self.open.insert(id, it.i("position"));
                    self.open_positions.insert(it.i("position"));
                }
            }
        }
        for e in &step.events {
            if let ThreadEvent::Item { item, phase } = e {
                let id = item.st("itemId").to_string();
                match phase {
                    Phase::Ask => {
                        if !self.asks.insert(id.clone()) {
                            return Err(Violation::AskTwice(id));
                        }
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
        if let (true, Some(from)) = (paged, self.cursor) {
            if cursor < from && !self.open_positions.contains(&(cursor + 1)) {
                return Err(Violation::CursorBack { from, to: cursor });
            }
        }
        // the probe places the cursor anew; from then on it is checked
        self.cursor = Some(cursor);
        Ok(step)
    }
}

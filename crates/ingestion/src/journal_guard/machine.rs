//! Pure durability-mode state machine of the guard (ADR-0001 §3).
//!
//! Time is injected with every observation; nothing here touches a clock or
//! the database. The runner executes the returned action and calls
//! [`Machine::confirm`] only after it succeeded, so a failed action is decided
//! again on the next tick with the streaks intact.
use super::timings::GuardTimings;
use tokio::time::Instant;

/// One primary observation of a tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observation {
    pub at: Instant,
    /// A standby is `streaming` with `sync_state = 'sync'`.
    pub sync_streaming: bool,
    /// Highest flush LSN of such a synchronous streaming standby.
    pub sync_flush: Option<u64>,
    /// An `ingest_writer` COMMIT waits for SyncRep longer than 10 s.
    pub syncrep_stalled: bool,
    /// `journal_standby` streams with flush lag < 16 MiB.
    pub return_ready: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// `synchronous_standby_names = 'journal_standby'`, last row synchronous.
    Synchronous,
    /// Parameter empty, last row degraded.
    Degraded,
    /// Parameter restored, last row still degraded until the standby flushed
    /// `to_lsn` (sampled once the restored parameter is effective).
    Returning { to_lsn: Option<u64> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryCause {
    NoSyncStandby,
    SyncRepWait,
}

impl EntryCause {
    pub const fn code(self) -> &'static str {
        match self {
            Self::NoSyncStandby => "no_sync_standby",
            Self::SyncRepWait => "syncrep_wait",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Wait,
    /// INSERT degraded(from_lsn), then ALTER SYSTEM '' and reload.
    Enter {
        cause: EntryCause,
        from_lsn: Option<u64>,
    },
    /// `journal.allow_degraded` is off: report once per episode, change nothing.
    Refuse {
        cause: EntryCause,
    },
    /// ALTER SYSTEM 'journal_standby' and reload; the log row comes later.
    StartReturn,
    /// The restored parameter is effective: sample `to_lsn`.
    SampleReturnLsn,
    /// The standby flushed `to_lsn`: INSERT synchronous(to_lsn, caught_up_lsn).
    CloseReturn {
        to_lsn: u64,
        caught_up_lsn: u64,
    },
    /// The standby failed again before the return was logged: ALTER SYSTEM
    /// '' and reload; the open degraded row stays the last row.
    AbortReturn {
        cause: EntryCause,
    },
}

#[derive(Clone, Debug)]
pub struct Machine {
    timings: GuardTimings,
    allow_degraded: bool,
    mode: Mode,
    entered_at: Option<Instant>,
    unhealthy_since: Option<Instant>,
    ready_since: Option<Instant>,
    last_sync_flush: Option<u64>,
    refusal_reported: bool,
}

impl Machine {
    /// `entered_at`: the previous entry for the 5 min spacing (start-up uses
    /// the `at` of the last degraded row).
    pub fn new(
        timings: GuardTimings,
        allow_degraded: bool,
        mode: Mode,
        entered_at: Option<Instant>,
    ) -> Self {
        Self {
            timings,
            allow_degraded,
            mode,
            entered_at,
            unhealthy_since: None,
            ready_since: None,
            last_sync_flush: None,
            refusal_reported: false,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Updates the streaks with one observation and decides the next action.
    pub fn step(&mut self, seen: Observation) -> Action {
        self.track(seen);
        match self.mode {
            Mode::Synchronous => self.synchronous(seen),
            Mode::Degraded => self.degraded(seen),
            Mode::Returning { to_lsn } => self.returning(seen, to_lsn),
        }
    }

    fn track(&mut self, seen: Observation) {
        if let Some(flush) = seen.sync_flush {
            self.last_sync_flush = Some(self.last_sync_flush.map_or(flush, |old| old.max(flush)));
        }
        if seen.sync_streaming {
            self.unhealthy_since = None;
        } else if self.unhealthy_since.is_none() {
            self.unhealthy_since = Some(seen.at);
        }
        // An episode ends only when no entry cause is left: a slow sync
        // standby with a long SyncRep wait stays one reported episode.
        if seen.sync_streaming && !seen.syncrep_stalled {
            self.refusal_reported = false;
        }
        if !seen.return_ready {
            self.ready_since = None;
        } else if self.ready_since.is_none() {
            self.ready_since = Some(seen.at);
        }
    }

    /// Entry cause if the standby is lost (10 s) or a COMMIT waits too long.
    fn entry_cause(&self, seen: Observation) -> Option<EntryCause> {
        let lost = self
            .unhealthy_since
            .is_some_and(|since| seen.at.duration_since(since) >= self.timings.entry);
        if lost {
            Some(EntryCause::NoSyncStandby)
        } else if seen.syncrep_stalled {
            Some(EntryCause::SyncRepWait)
        } else {
            None
        }
    }

    fn synchronous(&mut self, seen: Observation) -> Action {
        let Some(cause) = self.entry_cause(seen) else {
            return Action::Wait;
        };
        if self.allow_degraded {
            return Action::Enter {
                cause,
                from_lsn: self.last_sync_flush,
            };
        }
        if self.refusal_reported {
            return Action::Wait;
        }
        self.refusal_reported = true;
        Action::Refuse { cause }
    }

    fn degraded(&self, seen: Observation) -> Action {
        let streak = self
            .ready_since
            .is_some_and(|since| seen.at.duration_since(since) >= self.timings.return_streak);
        let spaced = self
            .entered_at
            .is_none_or(|entered| seen.at.duration_since(entered) >= self.timings.return_spacing);
        if streak && spaced {
            Action::StartReturn
        } else {
            Action::Wait
        }
    }

    fn returning(&mut self, seen: Observation, to_lsn: Option<u64>) -> Action {
        if let Some(cause) = self.entry_cause(seen) {
            if self.allow_degraded {
                return Action::AbortReturn { cause };
            }
            if !self.refusal_reported {
                self.refusal_reported = true;
                return Action::Refuse { cause };
            }
            return Action::Wait;
        }
        match (to_lsn, seen.sync_flush) {
            (None, Some(_)) if seen.sync_streaming => Action::SampleReturnLsn,
            (Some(to_lsn), Some(flushed)) if seen.sync_streaming && flushed >= to_lsn => {
                Action::CloseReturn {
                    to_lsn,
                    caught_up_lsn: flushed,
                }
            }
            _ => Action::Wait,
        }
    }

    /// The runner executed `action` successfully at `at`.
    pub fn confirm(&mut self, action: Action, at: Instant) {
        match action {
            Action::Enter { .. } | Action::AbortReturn { .. } => {
                self.mode = Mode::Degraded;
                self.entered_at = Some(at);
                self.ready_since = None;
            }
            Action::StartReturn => {
                self.mode = Mode::Returning { to_lsn: None };
                self.unhealthy_since = None;
            }
            Action::CloseReturn { .. } => self.mode = Mode::Synchronous,
            Action::Wait | Action::Refuse { .. } => {}
            Action::SampleReturnLsn => {}
        }
    }

    /// `SampleReturnLsn` succeeded with this `pg_current_wal_lsn()`.
    pub fn sampled(&mut self, to_lsn: u64) {
        if let Mode::Returning { to_lsn: None } = self.mode {
            self.mode = Mode::Returning {
                to_lsn: Some(to_lsn),
            };
        }
    }
}

#[cfg(test)]
mod tests;

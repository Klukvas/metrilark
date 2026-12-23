//! How long `sampler_cursor` has stayed behind `journal_cursor`
//! (4-08 `sampler_cursor_lag`; ADR-0001 §9: the cleanup bound is the minimum
//! of the two, so a sampler that lags holds the journal's drops back).
//!
//! The leader looks at both cursors once per tick, after the cycle (and its
//! catch-up) committed, with the statement the start-up recount already uses:
//! one row, five granted columns of each cursor. `Sc` is behind `J` when `J`
//! is the greater position (the recount's `Subtract` interval); `Sc` ahead of
//! `J` is the worker lagging, not the sampler. The age is that of the oldest
//! position not yet consumed: a streak starts at the first tick that finds
//! `Sc` behind and remembers that `J`; it ends once `Sc` has passed the
//! remembered `J` (or at a tick with `Sc` caught up), and if `J` has moved on
//! by then the next streak starts from that tick with the new `J`. A sampler
//! that keeps consuming stays near 0 however fast `J` moves.
//! A pass that did not commit a cycle (no seed yet, closed, failed) makes no
//! observation and the gauge keeps its last value. The state lives and dies
//! with the leadership: dropping it sets the gauge to 0, so a former leader
//! never keeps a non-zero value (the rule takes `max` over instances). A
//! restart forgets the age: the alert fires later, never falsely.
use super::error::SamplerError;
use super::leader::bounded;
use super::recount::{Interval, interval};
use super::runner::STEP_BOUND;
use super::sql::upkeep::{self, Cursors};
use super::types::Position;
use sqlx::PgConnection;
use std::time::Instant;

/// `Sc` behind `J`: the position the sampler has to pass to catch up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Behind {
    pub sampler: Option<Position>,
    pub journal: Position,
}

#[derive(Debug)]
struct Streak {
    since: Instant,
    target: Position,
}

/// A streak starts at the first tick that finds the sampler behind and
/// remembers that `J`. It ends once `Sc` has passed the remembered `J`; if
/// `J` has moved on meanwhile, the next streak starts from that tick with the
/// new `J`. So the age is the age of the oldest position not yet consumed: a
/// sampler that keeps consuming stays near 0 however fast `J` moves, one that
/// stands still grows.
#[derive(Debug, Default)]
pub(super) struct CursorLag {
    streak: Option<Streak>,
}

impl CursorLag {
    /// Seconds the oldest unconsumed position has waited, 0 when caught up.
    pub(super) fn observe(&mut self, now: Instant, behind: Option<Behind>) -> f64 {
        let Some(behind) = behind else {
            self.streak = None;
            return 0.0;
        };
        let passed = self.streak.as_ref().is_some_and(|streak| {
            behind
                .sampler
                .is_some_and(|sampler| sampler >= streak.target)
        });
        if passed {
            self.streak = None;
        }
        let streak = self.streak.get_or_insert(Streak {
            since: now,
            target: behind.journal,
        });
        now.saturating_duration_since(streak.since).as_secs_f64()
    }
}

impl Drop for CursorLag {
    fn drop(&mut self) {
        publish(0.0);
    }
}

/// The series exists on every instance from its start; only the leader moves it.
pub(super) fn publish_zero() {
    publish(0.0);
}

fn publish(seconds: f64) {
    metrics::gauge!("budget_sampler_cursor_behind_seconds").set(seconds);
}

/// The lag of `Sc` behind `J`, `None` when caught up. A cursor that cannot be
/// compared (a missing row, a partial position, another origin) is a failed
/// observation.
pub(super) fn behind(cursors: &Cursors) -> Result<Option<Behind>, &'static str> {
    let journal = cursors.journal?.ok_or("journal_cursor_missing")?;
    let sampler = cursors.sampler?.ok_or("sampler_cursor_missing")?;
    match interval(journal, sampler).map_err(|_| "cursor_origins_differ")? {
        Interval::Subtract { lower, upper } => Ok(Some(Behind {
            sampler: lower,
            journal: upper,
        })),
        _ => Ok(None),
    }
}

/// One observation. Costs one single-row read on the leader session per tick
/// (every 5 s), nothing on a follower. A failure is counted here; the caller
/// reports it as a failed step and keeps the loop going.
pub(super) async fn observe(
    connection: &mut PgConnection,
    lag: &mut CursorLag,
    now: Instant,
) -> Result<(), SamplerError> {
    let outcome = async {
        let cursors = bounded("cursor_lag", STEP_BOUND, async {
            upkeep::cursors(connection)
                .await
                .map_err(|error| SamplerError::database("cursor_lag", &error))
        })
        .await?;
        behind(&cursors).map_err(|reason| SamplerError::InvalidRow {
            step: "cursor_lag",
            reason,
        })
    }
    .await;
    match outcome {
        Ok(found) => {
            publish(lag.observe(now, found));
            Ok(())
        }
        Err(error) => {
            metrics::counter!("budget_sampler_cursor_lag_read_failures_total").increment(1);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Behind, CursorLag, Cursors, behind, publish_zero};
    use crate::budget_sampler::types::{Cursor, Origin, Position};
    use crate::http::tests::recorder::CounterLog;
    use std::time::{Duration, Instant};
    use uuid::Uuid;

    fn origin(epoch: i32) -> Origin {
        Origin {
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(2),
            epoch,
        }
    }

    fn at(origin: Origin, position: Option<(u64, i64)>) -> Result<Option<Cursor>, &'static str> {
        Ok(Some(Cursor {
            origin,
            position: position.map(|(txid, seq)| Position { txid, seq }),
        }))
    }

    fn position(txid: u64, seq: i64) -> Position {
        Position { txid, seq }
    }

    #[test]
    fn the_sampler_is_behind_only_when_the_journal_cursor_is_the_greater() {
        let one = origin(1);
        let pair = |journal, sampler| Cursors {
            journal: at(one, journal),
            sampler: at(one, sampler),
        };
        let lag = |sampler, journal| Ok(Some(Behind { sampler, journal }));
        assert_eq!(behind(&pair(Some((7, 3)), Some((7, 3)))), Ok(None));
        assert_eq!(
            behind(&pair(Some((7, 3)), Some((7, 2)))),
            lag(Some(position(7, 2)), position(7, 3))
        );
        assert_eq!(
            behind(&pair(Some((7, 3)), None)),
            lag(None, position(7, 3)),
            "Sc is bottom"
        );
        assert_eq!(
            behind(&pair(Some((7, 3)), Some((8, 0)))),
            Ok(None),
            "Sc ahead is the worker's lag"
        );
        assert_eq!(behind(&pair(None, Some((8, 0)))), Ok(None));
        assert_eq!(behind(&pair(None, None)), Ok(None));
    }

    #[test]
    fn a_cursor_that_cannot_be_compared_is_a_failed_observation() {
        let one = origin(1);
        let cursors = |journal, sampler| Cursors { journal, sampler };
        assert_eq!(
            behind(&cursors(Ok(None), at(one, None))),
            Err("journal_cursor_missing")
        );
        assert_eq!(
            behind(&cursors(at(one, None), Ok(None))),
            Err("sampler_cursor_missing")
        );
        assert_eq!(
            behind(&cursors(at(one, Some((1, 1))), at(origin(2), Some((1, 1))))),
            Err("cursor_origins_differ")
        );
        assert_eq!(
            behind(&cursors(Err("partial_position"), at(one, None))),
            Err("partial_position")
        );
    }

    fn lag_at(sampler: u64, journal: u64) -> Option<Behind> {
        Some(Behind {
            sampler: Some(position(sampler, 0)),
            journal: position(journal, 0),
        })
    }

    #[test]
    fn a_sampler_that_keeps_consuming_never_ages_however_fast_the_journal_moves() {
        let start = Instant::now();
        let mut lag = CursorLag::default();
        // Every tick: J is ahead of Sc, but Sc passes the J of the tick before.
        let mut journal = 100;
        let mut sampler = 0;
        for tick in 0..200_u64 {
            let now = start + Duration::from_secs(5 * tick);
            let age = lag.observe(now, lag_at(sampler, journal));
            assert!(age <= 5.0, "tick {tick}: {age}");
            sampler = journal;
            journal += 10;
        }
    }

    #[test]
    fn a_frozen_sampler_ages_while_the_journal_moves_and_a_catch_up_ends_it() {
        let start = Instant::now();
        let at_s = |seconds| start + Duration::from_secs(seconds);
        let mut lag = CursorLag::default();
        assert_eq!(lag.observe(at_s(0), None), 0.0);
        assert_eq!(
            lag.observe(at_s(5), lag_at(10, 20)),
            0.0,
            "first tick behind"
        );
        assert_eq!(lag.observe(at_s(10), lag_at(10, 30)), 5.0);
        assert_eq!(lag.observe(at_s(305), lag_at(10, 99)), 300.0);
        assert_eq!(lag.observe(at_s(310), None), 0.0, "caught up");
        assert_eq!(lag.observe(at_s(315), lag_at(99, 120)), 0.0, "a new streak");
    }

    #[test]
    fn passing_the_remembered_position_starts_a_new_streak_from_the_new_one() {
        let start = Instant::now();
        let at_s = |seconds| start + Duration::from_secs(seconds);
        let mut lag = CursorLag::default();
        lag.observe(at_s(0), lag_at(0, 10));
        assert_eq!(
            lag.observe(at_s(100), lag_at(5, 50)),
            100.0,
            "Sc has not passed 10"
        );
        assert_eq!(
            lag.observe(at_s(200), lag_at(10, 60)),
            0.0,
            "passed 10: restart"
        );
        assert_eq!(lag.observe(at_s(230), lag_at(40, 70)), 30.0, "waits for 60");
    }

    #[test]
    fn the_series_starts_at_zero_and_leadership_loss_resets_it() {
        let recorder = CounterLog::default();
        let _local = metrics::set_default_local_recorder(&recorder);
        let name = "budget_sampler_cursor_behind_seconds";
        publish_zero();
        assert_eq!(recorder.gauge(name), Some(0.0));
        let mut lag = CursorLag::default();
        let now = Instant::now();
        let behind = lag_at(1, 2);
        lag.observe(now, behind);
        super::publish(lag.observe(now + Duration::from_secs(400), behind));
        assert_eq!(recorder.gauge(name), Some(400.0));
        drop(lag);
        assert_eq!(
            recorder.gauge(name),
            Some(0.0),
            "the former leader is quiet"
        );
    }
}

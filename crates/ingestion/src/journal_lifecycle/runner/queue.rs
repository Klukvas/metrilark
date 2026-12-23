//! The rounds of one pass: unfinished rounds with work left on the primary
//! and due pairs first, rounds that wait only for the standby last.
use super::filing::{Place, Position};
use super::{Catalog, Lifecycle, LifecycleError, TickReport, error_sqlstate};
use crate::journal_lifecycle::events::LifecycleEvent;
use crate::journal_lifecycle::machine::Recorded;
use crate::journal_lifecycle::round::{RoundOutcome, STANDBY_UNCONFIRMED, YIELDS_TO_DUE, recorded};
use crate::journal_lifecycle::{schedule, sql};
use crate::journal_readback::Manifest;
use chrono::{DateTime, Utc};
use uuid::Uuid;

impl Lifecycle {
    /// The recorded phases of a captured round and its `standby_end`, from
    /// one read of the manifest; None before capture.
    pub(super) async fn recorded_of(
        &self,
        operation_id: Uuid,
    ) -> Result<Option<(Recorded, DateTime<Utc>)>, LifecycleError> {
        let rows = sql::export(&self.pools.primary, operation_id, "status")
            .await
            .map_err(LifecycleError::sql("export_status"))?;
        Ok(rows
            .iter()
            .filter(|row| row.row_kind == "manifest")
            .find_map(|row| {
                row.header
                    .as_deref()
                    .and_then(|header| Manifest::from_header(header).ok())
            })
            .map(|manifest| (recorded(&manifest), self.deadlines(&manifest).standby_end)))
    }

    /// Re-files `hour` after a drive. A failed read of the position keeps
    /// the hour where it was (see `filing::next_place`) and is returned.
    async fn track(
        &mut self,
        hour: DateTime<Utc>,
        operation_id: Uuid,
        outcome: &RoundOutcome,
    ) -> Result<(), LifecycleError> {
        let read = if outcome.finished() {
            Ok(Position::Finished)
        } else {
            self.recorded_of(operation_id).await.map(position)
        };
        let filed = read.as_ref().map_or(Position::Unread, |known| *known);
        self.filing = std::mem::take(&mut self.filing).filed(hour, filed);
        read.map(|_| ())
    }

    async fn drive_tracked(
        &mut self,
        hour: DateTime<Utc>,
        dataset_id: Uuid,
        report: &mut TickReport,
    ) -> Result<RoundOutcome, LifecycleError> {
        let outcome = match self.drive(hour).await {
            Ok(outcome) => outcome,
            Err(error) => {
                // The drive may have failed after its DROP: the leaves are
                // gone and discovery will not list the pair again, so the
                // filing is what brings the round back next pass.
                self.filing = std::mem::take(&mut self.filing).filed(hour, Position::Unread);
                return Err(error);
            }
        };
        let operation_id = schedule::operation_id(dataset_id, hour);
        self.track(hour, operation_id, &outcome).await?;
        report.rounds.push((operation_id, outcome.clone()));
        Ok(outcome)
    }

    /// Unfinished rounds with work left on the primary, oldest first, then
    /// due pairs by due, one round at a time. A round that waits only for
    /// the standby is never driven here: its wait would come before a newly
    /// due pair.
    ///
    /// A round error never ends the queue by itself; only an error every
    /// round shares does (no lead, journal not active, a primary that did
    /// not answer, see `ends_rest`). The staged names of both keytables are
    /// fixed, so while a failed round still holds one of them the queue
    /// drives on only the rounds that are already captured: a new capture
    /// beside a staged leaf would be refused as `stage_failed` and close
    /// admission. Each pair left without a capture is returned with the
    /// result; it holds forward work and confirmations until its dispatch
    /// deadline, and the next pass retries the failed round first and then
    /// takes it. The first round error is returned, each later one is a
    /// `StepFailed` event.
    pub(super) async fn drive_queue(
        &mut self,
        dataset_id: Uuid,
        now: DateTime<Utc>,
        catalog: &Catalog,
        report: &mut TickReport,
    ) -> (Result<(), LifecycleError>, Vec<DateTime<Utc>>) {
        let mut queue = self.filing.open();
        queue.extend(
            Self::due_hours(now, catalog)
                .into_iter()
                .filter(|hour| self.filing.place(*hour) == Place::Absent),
        );
        let mut errors = Vec::new();
        let mut uncaptured = Vec::new();
        let mut staged_names_held = false;
        for hour in queue {
            if self.filing.place(hour) == Place::AwaitingStandby {
                continue;
            }
            let operation_id = schedule::operation_id(dataset_id, hour);
            if staged_names_held && !self.captured(operation_id).await {
                uncaptured.push(hour);
                continue;
            }
            match self.drive_tracked(hour, dataset_id, report).await {
                Ok(_) => {}
                Err(error) if super::ends_rest(&error) => {
                    // No further query: the primary did not answer, and the
                    // pass ends here, so no guard of it reads `uncaptured`.
                    self.report_errors("rounds", errors);
                    return (Err(error), uncaptured);
                }
                Err(error) => {
                    if !self.captured(operation_id).await {
                        uncaptured.push(hour);
                    }
                    staged_names_held |= self.staged_names_held().await;
                    errors.push(error);
                }
            }
        }
        (self.first_error("rounds", errors), uncaptured)
    }

    /// Whether the round of `operation_id` has a manifest; an unreadable
    /// manifest counts as none, so its pair waits instead of being staged.
    async fn captured(&self, operation_id: Uuid) -> bool {
        matches!(self.recorded_of(operation_id).await, Ok(Some(_)))
    }

    /// Whether a staged keytable name is taken after a round error: a
    /// failed check counts as taken, so no new capture is tried beside it.
    async fn staged_names_held(&self) -> bool {
        sql::staged_names_held(&self.pools.primary)
            .await
            .unwrap_or(true)
    }

    /// Rounds that already waited only for the standby when the pass began,
    /// oldest first. The walk ends only on what every waiting round shares
    /// (see `walk_after`); a round that stays unconfirmed or fails for its
    /// own reason (an actor error of its operation, an error of its drive) is
    /// retried next pass while the walk goes on: confirmations take no DDL
    /// and no primary lock. The first such error is returned after the walk,
    /// each later one is a `StepFailed` event; without the lead or an active
    /// journal, and when the admission check itself fails, the walk returns
    /// that error at once (the round errors kept so far become events). A
    /// confirmation is admitted only if its expected length (an estimate,
    /// see `schedule::confirmation_worst_case`) fits before the nearest due
    /// pair, weighed from `pass_start`, whose missed dispatch would close
    /// admission for good; while it runs, its readback yields cooperatively
    /// before each long step that no longer fits. A primary that hangs after
    /// admission can still delay the pass. Newer rounds have later
    /// `standby_end`s and longer estimates, so the walk stops at the first
    /// round that is not admitted.
    pub(super) async fn confirm_standby(
        &mut self,
        deferred: &[(DateTime<Utc>, DateTime<Utc>)],
        pass_start: DateTime<Utc>,
        dataset_id: Uuid,
        report: &mut TickReport,
    ) -> Result<(), LifecycleError> {
        let mut failed = Vec::new();
        for (hour, standby_end) in deferred {
            if self.filing.place(*hour) != Place::AwaitingStandby {
                continue;
            }
            let clearance = match self.clear_of_due(pass_start).await {
                Ok(clearance) => clearance,
                Err(error) => {
                    self.report_errors("confirm_standby", failed);
                    return Err(error);
                }
            };
            if !clearance.clear
                || !schedule::confirmation_allowed(
                    clearance.now,
                    clearance.next_due,
                    *standby_end,
                    &self.timings,
                )
            {
                break;
            }
            self.yield_at = clearance
                .next_due
                .and_then(|due| schedule::local_deadline(clearance.read_at, clearance.now, due));
            let driven = self.drive_tracked(*hour, dataset_id, report).await;
            self.yield_at = None;
            match walk_after(driven) {
                Walk::End => break,
                Walk::Next(None) => {}
                Walk::Next(Some(error)) => failed.push(error),
                Walk::Abort(error) => {
                    self.report_errors("confirm_standby", failed);
                    return Err(error);
                }
            }
        }
        self.first_error("confirm_standby", failed)
    }

    /// The first round error of `part`; each later one stays visible as an
    /// event, since only one error reaches the caller.
    fn first_error(
        &mut self,
        part: &'static str,
        failed: Vec<LifecycleError>,
    ) -> Result<(), LifecycleError> {
        let mut failed = failed.into_iter();
        let first = failed.next();
        self.report_errors(part, failed);
        first.map_or(Ok(()), Err)
    }

    fn report_errors(
        &mut self,
        part: &'static str,
        failed: impl IntoIterator<Item = LifecycleError>,
    ) {
        for error in failed {
            self.emit(LifecycleEvent::StepFailed {
                step: part,
                sqlstate: error_sqlstate(&error),
            });
        }
    }
}

/// What the standby walk does after one confirmation.
#[derive(Debug, PartialEq, Eq)]
enum Walk {
    /// A reason every waiting round shares: the walk ends without an error.
    End,
    /// The next waiting round is tried; a round error is kept for the caller.
    Next(Option<LifecycleError>),
    /// Without the lead or an active journal the pass stops here.
    Abort(LifecycleError),
}

/// The walk ends only on a reason shared by every round that waits for the
/// same standby. Its replay only moves forward, so a fence it did not reach
/// in time is not reached for the later rounds either, and each wait would
/// hold the pass again; a yield means the nearest due pair is close for all
/// of them. Anything else belongs to one operation.
fn walk_after(driven: Result<RoundOutcome, LifecycleError>) -> Walk {
    match driven {
        Err(error @ (LifecycleError::NotLeader | LifecycleError::NotActive)) => Walk::Abort(error),
        Err(error) => Walk::Next(Some(error)),
        Ok(RoundOutcome::Unfinished(STANDBY_UNCONFIRMED | YIELDS_TO_DUE)) => Walk::End,
        Ok(_) => Walk::Next(None),
    }
}

/// A recorded `complete` ends the round (also when another leader wrote it
/// or its reply was lost): driving it again would only report `done`.
fn position(recorded: Option<(Recorded, DateTime<Utc>)>) -> Position {
    match recorded {
        Some((recorded, _)) if recorded.complete => Position::Finished,
        Some((recorded, standby_end)) if recorded.awaits_standby_only() => {
            Position::StandbyOnly { standby_end }
        }
        _ => Position::PrimaryWork,
    }
}

#[cfg(test)]
mod tests {
    use super::{Walk, position, walk_after};
    use crate::journal_lifecycle::LifecycleError;
    use crate::journal_lifecycle::Recorded;
    use crate::journal_lifecycle::round::{RoundOutcome, STANDBY_UNCONFIRMED, YIELDS_TO_DUE};
    use crate::journal_lifecycle::runner::filing::Position;
    use chrono::{DateTime, Utc};

    fn end() -> DateTime<Utc> {
        DateTime::from_timestamp(1_763_366_400, 0).expect("end")
    }

    #[test]
    fn a_recorded_complete_finishes_the_round() {
        let captured = Recorded {
            pre_drop: Some(true),
            ..Recorded::default()
        };
        let dropped = Recorded {
            drop_committed: true,
            ..captured
        };
        let primary = Recorded {
            primary: Some(true),
            ..dropped
        };
        let standby = Recorded {
            standby: Some(true),
            ..primary
        };
        let standby_only = Position::StandbyOnly { standby_end: end() };
        let table = [
            (captured, Position::PrimaryWork),
            (dropped, Position::PrimaryWork),
            (primary, standby_only),
            (
                Recorded {
                    incident: true,
                    ..primary
                },
                standby_only,
            ),
            (standby, Position::PrimaryWork),
            (
                Recorded {
                    complete: true,
                    ..standby
                },
                Position::Finished,
            ),
            (
                Recorded {
                    complete: true,
                    ..primary
                },
                Position::Finished,
            ),
        ];
        for (recorded, expected) in table {
            assert_eq!(position(Some((recorded, end()))), expected, "{recorded:?}");
        }
        assert_eq!(position(None), Position::PrimaryWork);
    }

    fn sql() -> LifecycleError {
        LifecycleError::Sql {
            step: "export_status",
            sqlstate: Some("XX000".to_owned()),
        }
    }

    #[test]
    fn only_shared_reasons_end_the_standby_walk() {
        let complete = RoundOutcome::Complete {
            round_ms: 1,
            standby_ms: 1,
        };
        let table = [
            (Ok(RoundOutcome::Unfinished(STANDBY_UNCONFIRMED)), Walk::End),
            (Ok(RoundOutcome::Unfinished(YIELDS_TO_DUE)), Walk::End),
            (
                Ok(RoundOutcome::Unfinished("receipt_conflict")),
                Walk::Next(None),
            ),
            (
                Ok(RoundOutcome::Unfinished("actor_timeout")),
                Walk::Next(None),
            ),
            (Ok(RoundOutcome::Unfinished("done")), Walk::Next(None)),
            (Ok(RoundOutcome::Unfinished("step_limit")), Walk::Next(None)),
            (Ok(RoundOutcome::Incident("recorded")), Walk::Next(None)),
            (
                Ok(RoundOutcome::Incident("standby_budget")),
                Walk::Next(None),
            ),
            (Ok(complete), Walk::Next(None)),
            (Ok(RoundOutcome::Paused), Walk::Next(None)),
            (Ok(RoundOutcome::NotDue), Walk::Next(None)),
            (Ok(RoundOutcome::Refused("stage_failed")), Walk::Next(None)),
            (Err(sql()), Walk::Next(Some(sql()))),
            (
                Err(LifecycleError::Export("manifest")),
                Walk::Next(Some(LifecycleError::Export("manifest"))),
            ),
            (
                Err(LifecycleError::NotLeader),
                Walk::Abort(LifecycleError::NotLeader),
            ),
            (
                Err(LifecycleError::NotActive),
                Walk::Abort(LifecycleError::NotActive),
            ),
        ];
        for (driven, expected) in table {
            let shown = format!("{driven:?}");
            assert_eq!(walk_after(driven), expected, "{shown}");
        }
    }
}

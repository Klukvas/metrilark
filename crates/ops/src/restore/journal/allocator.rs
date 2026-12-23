//! The allocator helpers of ADR-0001 §4а over one `failover` session on the
//! active writer and one on the candidate standby.

use std::time::Duration;

use serde_json::Value;
use sqlx::PgConnection;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::restore::core::allocator::{AllocatorError, JournalPrimary, JournalTarget, Meta, Phase};
use crate::restore::core::host_record::{Slot, parse_lsn};

/// The active writer.
#[derive(Debug)]
pub struct Primary {
    connection: PgConnection,
}

impl Primary {
    pub fn new(connection: PgConnection) -> Self {
        Self { connection }
    }

    pub fn into_inner(self) -> PgConnection {
        self.connection
    }
}

/// The candidate standby; replay is polled until `deadline`.
#[derive(Debug)]
pub struct Target {
    connection: PgConnection,
    deadline: Duration,
    interval: Duration,
}

impl Target {
    pub fn new(connection: PgConnection, deadline: Duration, interval: Duration) -> Self {
        Self {
            connection,
            deadline,
            interval,
        }
    }
}

impl JournalPrimary for Primary {
    async fn meta(&mut self) -> Result<Meta, AllocatorError> {
        read_meta(&mut self.connection).await
    }

    async fn register_candidate(
        &mut self,
        parent: &Meta,
        expected_assignment: Option<Uuid>,
        target: Slot,
        target_incarnation: Uuid,
        assignment: Uuid,
    ) -> Result<(), AllocatorError> {
        sqlx::query("SELECT journal.register_candidate($1, $2, $3, $4, $5, $6)")
            .bind(parent.generation)
            .bind(parent.activation)
            .bind(expected_assignment)
            .bind(target.as_str())
            .bind(target_incarnation)
            .bind(assignment)
            .execute(&mut self.connection)
            .await
            .map_err(journal_error)?;
        Ok(())
    }

    async fn flush_lsn(&mut self) -> Result<String, AllocatorError> {
        sqlx::query("SELECT pg_catalog.pg_current_wal_flush_lsn()::text")
            .fetch_one(&mut self.connection)
            .await
            .map_err(journal_error)?
            .try_get(0)
            .map_err(journal_error)
    }

    async fn reserve(
        &mut self,
        parent_generation: i32,
        parent_activation: Uuid,
        assignment: Uuid,
        operation: Uuid,
        evidence: &Value,
    ) -> Result<i32, AllocatorError> {
        sqlx::query("SELECT journal.reserve_generation($1, $2, $3, $4, $5)")
            .bind(parent_generation)
            .bind(parent_activation)
            .bind(assignment)
            .bind(operation)
            .bind(evidence.clone())
            .fetch_one(&mut self.connection)
            .await
            .map_err(journal_error)?
            .try_get(0)
            .map_err(journal_error)
    }

    async fn publish(&mut self, child: i32, operation: Uuid) -> Result<(), AllocatorError> {
        sqlx::query("SELECT journal.publish_generation($1, $2)")
            .bind(child)
            .bind(operation)
            .execute(&mut self.connection)
            .await
            .map_err(journal_error)?;
        Ok(())
    }
}

impl JournalTarget for Target {
    async fn await_replay(&mut self, lsn: u64) -> Result<bool, AllocatorError> {
        let started = tokio::time::Instant::now();
        loop {
            let replayed: Option<String> =
                sqlx::query("SELECT pg_catalog.pg_last_wal_replay_lsn()::text")
                    .fetch_one(&mut self.connection)
                    .await
                    .map_err(journal_error)?
                    .try_get(0)
                    .map_err(journal_error)?;
            // NULL: not a standby, so it never replays the registration.
            let Some(replayed) = replayed else {
                return Err(AllocatorError::Refused("target_not_standby"));
            };
            if parse_lsn(&replayed).ok_or(AllocatorError::Journal("lsn_parse"))? >= lsn {
                return Ok(true);
            }
            if started.elapsed() >= self.deadline {
                return Ok(false);
            }
            tokio::time::sleep(self.interval).await;
        }
    }

    async fn meta(&mut self) -> Result<Meta, AllocatorError> {
        read_meta(&mut self.connection).await
    }
}

async fn read_meta(connection: &mut PgConnection) -> Result<Meta, AllocatorError> {
    let row = sqlx::query("SELECT dataset_id, generation, activation_id, phase, active_slot, incarnation, designated_target, target_incarnation, assignment_id, operation_id FROM journal.journal_meta")
        .fetch_optional(connection)
        .await
        .map_err(journal_error)?
        .ok_or(AllocatorError::Refused("meta_missing"))?;
    meta_from(&row)
}

fn meta_from(row: &PgRow) -> Result<Meta, AllocatorError> {
    let slot = |text: String| Slot::parse(&text).ok_or(AllocatorError::Journal("meta_slot"));
    let phase = match row.try_get::<String, _>(3).map_err(journal_error)?.as_str() {
        "pending" => Phase::Pending,
        "active" => Phase::Active,
        _ => return Err(AllocatorError::Journal("meta_phase")),
    };
    Ok(Meta {
        dataset: row.try_get(0).map_err(journal_error)?,
        generation: row.try_get(1).map_err(journal_error)?,
        activation: row.try_get(2).map_err(journal_error)?,
        phase,
        active_slot: slot(row.try_get(4).map_err(journal_error)?)?,
        incarnation: row.try_get(5).map_err(journal_error)?,
        designated_target: row
            .try_get::<Option<String>, _>(6)
            .map_err(journal_error)?
            .map(slot)
            .transpose()?,
        target_incarnation: row.try_get(7).map_err(journal_error)?,
        assignment: row.try_get(8).map_err(journal_error)?,
        operation: row.try_get(9).map_err(journal_error)?,
    })
}

/// The allocator's own SQLSTATEs by meaning; the rest by class.
fn journal_error(error: sqlx::Error) -> AllocatorError {
    let code = error
        .as_database_error()
        .and_then(|database| database.code().map(|code| code.into_owned()));
    AllocatorError::Journal(match code.as_deref() {
        Some("42501") => "permission_denied",
        Some("55000") => "cas_refused",
        Some("22004" | "22023") => "invalid_argument",
        // Any other SQLSTATE is still the database's answer, not a lost
        // connection: only the transient classes stay retryable.
        Some(_) => match metrilark_processing::sqlx_error_class(&error) {
            "db_error" => "db_refused",
            class => class,
        },
        // Without an answer from the database only a lost or refused
        // connection is transient; a decode or a missing row would repeat.
        None if metrilark_ingestion::journal_init::connection_lost(&error) => "db_connection",
        None => "db_unreadable",
    })
}

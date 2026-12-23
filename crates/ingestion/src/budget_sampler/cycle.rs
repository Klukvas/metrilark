//! One sampler cycle k (ADR-0001 §8, §9; 2-01 S6 D1, D2).
//!
//! 1. `T_k := clock_timestamp()` before the snapshot;
//! 2. REPEATABLE READ READ ONLY: `h := pg_snapshot_xmin`, `X_k :=
//!    pg_snapshot_xmax`, state (fail closed), and the read range `(Sc, U]` of
//!    rows with `txid < h` within the cycle limits (server-side, O(1) here);
//! 3. free space (fresh guard or `db_size()` estimate) and horizon lag;
//! 4. one short READ WRITE transaction under the leader lock: counters of
//!    `(Sc, U]` (must equal the read range), NULL-safe cursor CAS, own
//!    heartbeat, snapshot rows with one `written_at`, the cycle hook, COMMIT.
use super::config::{LAG_PROBE_ROWS, SamplerConfig};
use super::error::SamplerError;
use super::hook::SamplerCycleHook;
use super::hooks::Hooks;
use super::horizon::{HorizonRing, rows_lag};
use super::sql::{self, Bounds, Published};
use super::transaction::{abort, begin_guarded, commit};
use super::types::{Cursor, CycleDelta, Position, Readiness, parse_xid8, readiness};
use super::volume::{DbSize, FreeSource, GuardDisk, Mode, free_bytes};
use chrono::{DateTime, Utc};
use sqlx::PgConnection;

/// What a committed cycle published.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Committed {
    pub delta: CycleDelta,
    pub free_source: FreeSource,
    pub organization_rows: i64,
    pub written_at: Option<DateTime<Utc>>,
    /// Readable rows were left by the cycle limits: run the next cycle now.
    pub truncated: bool,
    /// `db_size()` failed. The cycle still commits with `free_bytes = 0`.
    pub db_size_error: Option<SamplerError>,
}

/// The read snapshot of one cycle.
struct Read {
    observed_at: DateTime<Utc>,
    horizon_text: String,
    horizon: u64,
    xmax: u64,
    cursor: Cursor,
    to: Option<Position>,
    bounds: Bounds,
    guard: Option<GuardDisk>,
    mode: Mode,
}

pub(crate) struct Cycle<'a, H> {
    pub config: &'a SamplerConfig,
    pub hook: &'a H,
    pub hooks: &'a Hooks,
    /// `Σ total_bytes` of the key leaves, `None` when unknown or stale.
    pub key_bytes: Option<i64>,
}

impl<H: SamplerCycleHook> Cycle<'_, H> {
    pub(crate) async fn run(
        &self,
        connection: &mut PgConnection,
        ring: &mut HorizonRing,
    ) -> Result<Committed, SamplerError> {
        let observed_at = sql::clock(connection)
            .await
            .map_err(|error| SamplerError::database("cycle_clock", &error))?;
        self.hook
            .prepare(observed_at)
            .await
            .map_err(SamplerError::Hook)?;
        let read = self.read(connection, observed_at).await?;
        self.hooks.observe("cycle_read");
        self.hooks.after_snapshot().await;
        let key_bytes = self.key_bytes.ok_or(SamplerError::KeysStale)?;
        let mut db_size_error = None;
        let db_size = match read.guard.and_then(GuardDisk::fresh_free) {
            Some(_) => None,
            // Autocommit, outside any transaction. A failure keeps free_bytes
            // at 0 (VolumeLow) and is reported with its SQLSTATE.
            None => match sql::upkeep::db_size(connection).await {
                Ok((database_bytes, wal_bytes)) => Some(DbSize {
                    database_bytes,
                    wal_bytes,
                }),
                Err(error) => {
                    db_size_error = Some(SamplerError::database("db_size", &error));
                    None
                }
            },
        };
        let (free, free_source) = free_bytes(read.guard, Some(self.config.volume_bytes()), db_size);
        let lag_ring = ring.observe(read.observed_at, read.xmax, read.horizon);
        let lag = lag_ring.max(rows_lag(read.observed_at, read.bounds.oldest_unread));
        let published = Published {
            key_bytes,
            free_bytes: free,
            mode: read.mode.sql(),
            horizon_lag_ms: lag,
            counted: Cursor {
                origin: read.cursor.origin,
                position: read.to,
            },
        };
        let delta = CycleDelta {
            origin: read.cursor.origin,
            from: read.cursor.position,
            to: read.to,
            rows: read.bounds.rows,
            record_bytes: read.bounds.record_bytes,
            horizon: read.horizon,
            observed_at: read.observed_at,
        };
        begin_guarded(connection, Some(read.cursor.origin)).await?;
        let written = self.write(connection, &read, delta, published).await;
        match written {
            Ok((organization_rows, written_at)) => {
                commit(connection).await?;
                self.hooks.observe("cycle_committed");
                if written_at.is_some() {
                    self.hook
                        .committed(super::CyclePublication {
                            origin: delta.origin,
                            observed_at: read.observed_at,
                            xmax: read.xmax,
                            horizon: read.horizon,
                            truncated: read.bounds.truncated,
                        })
                        .await;
                }
                Ok(Committed {
                    delta,
                    free_source,
                    organization_rows,
                    written_at,
                    truncated: read.bounds.truncated,
                    db_size_error,
                })
            }
            Err(error) => Err(abort(connection, error).await),
        }
    }

    async fn read(
        &self,
        connection: &mut PgConnection,
        observed_at: DateTime<Utc>,
    ) -> Result<Read, SamplerError> {
        sql::begin_read(connection)
            .await
            .map_err(|error| SamplerError::database("begin_read", &error))?;
        let read = self.read_in_snapshot(connection, observed_at).await;
        match read {
            Ok(read) => {
                sql::commit(connection)
                    .await
                    .map_err(|error| SamplerError::database("commit_read", &error))?;
                Ok(read)
            }
            Err(error) => Err(abort(connection, error).await),
        }
    }

    async fn read_in_snapshot(
        &self,
        connection: &mut PgConnection,
        observed_at: DateTime<Utc>,
    ) -> Result<Read, SamplerError> {
        let state = sql::state(connection)
            .await
            .map_err(|error| SamplerError::database("cycle_state", &error))?;
        let invalid = |reason| SamplerError::InvalidRow {
            step: "cycle_state",
            reason,
        };
        let cursor = state.cursor.map_err(|_| SamplerError::Closed)?;
        let cursor = match readiness(state.meta, cursor, state.seed) {
            Readiness::Ready(cursor) => cursor,
            Readiness::Closed => return Err(SamplerError::Closed),
            Readiness::AwaitingSeed(reason) => return Err(SamplerError::AwaitingSeed(reason)),
            Readiness::InitCursor(_) => {
                return Err(SamplerError::AwaitingSeed(
                    super::types::AwaitReason::CursorMissing,
                ));
            }
        };
        let horizon_text = state.horizon.ok_or(invalid("horizon_missing"))?;
        let horizon = parse_xid8(&horizon_text).ok_or(invalid("horizon_unparsable"))?;
        let xmax = state
            .xmax
            .as_deref()
            .and_then(parse_xid8)
            .ok_or(invalid("xmax_unparsable"))?;
        let mode = Mode::from_last_row(state.mode.as_deref()).map_err(invalid)?;
        let limits = (
            self.config.cycle_rows(),
            LAG_PROBE_ROWS,
            self.config.cycle_bytes(),
        );
        let bounds = sql::bounds(connection, &horizon_text, cursor.position, limits)
            .await
            .map_err(|error| SamplerError::database("cycle_bounds", &error))?;
        let last = Position::from_columns(bounds.last_txid.as_deref(), bounds.last_seq).map_err(
            |reason| SamplerError::InvalidRow {
                step: "cycle_bounds",
                reason,
            },
        )?;
        let to = last.or(cursor.position);
        let guard = state
            .guard
            .map(|(free_bytes, age_ms)| GuardDisk { free_bytes, age_ms });
        Ok(Read {
            observed_at,
            horizon_text,
            horizon,
            xmax,
            cursor,
            to,
            bounds,
            guard,
            mode,
        })
    }

    /// Statements of the write transaction after the guard; COMMIT is the caller's.
    async fn write(
        &self,
        connection: &mut PgConnection,
        read: &Read,
        delta: CycleDelta,
        published: Published<'_>,
    ) -> Result<(i64, Option<DateTime<Utc>>), SamplerError> {
        if let (Some(to), true) = (read.to, read.bounds.rows > 0) {
            let applied = sql::apply(connection, &read.horizon_text, read.cursor.position, to)
                .await
                .map_err(|error| SamplerError::database("cycle_apply", &error))?;
            if (applied.rows, applied.record_bytes) != (read.bounds.rows, read.bounds.record_bytes)
            {
                return Err(SamplerError::InvalidRow {
                    step: "cycle_apply",
                    reason: "range_changed",
                });
            }
        }
        let moved = sql::move_cursor(connection, read.cursor, read.to)
            .await
            .map_err(|error| SamplerError::database("cycle_cursor", &error))?;
        if !moved {
            return Err(SamplerError::CasConflict);
        }
        sql::heartbeat(connection, self.config.instance_id())
            .await
            .map_err(|error| SamplerError::database("heartbeat", &error))?;
        sql::heartbeat_retention(connection)
            .await
            .map_err(|error| SamplerError::database("heartbeat_retention", &error))?;
        let written = sql::publish(connection, published)
            .await
            .map_err(|error| SamplerError::database("cycle_publish", &error))?;
        self.hook
            .apply(connection, &delta)
            .await
            .map_err(SamplerError::Hook)?;
        self.hooks.observe("cycle_before_commit");
        self.hooks.before_commit().await;
        Ok(written)
    }
}

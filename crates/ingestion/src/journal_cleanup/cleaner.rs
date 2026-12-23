//! One cleanup pass: forward leaves even while paused, then at most one
//! event hour dropped under the repeated ancestry check. H is never written.
use super::detach_watch::{self, DetachWatch};
use super::limits::CleanupLimits;
use super::sql::{self, Deleted};
use chrono::{DateTime, TimeDelta, Utc};
use sqlx::Error;
use sqlx::PgConnection;
use sqlx::PgPool;
use std::sync::Mutex;
use std::time::Instant;

use super::events::CleanupEvent;

#[derive(Debug)]
pub enum CleanupError {
    NotLeader,
    Sql {
        context: &'static str,
        source: Error,
    },
}

impl std::fmt::Display for CleanupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotLeader => f.write_str("cleanup is not the leader"),
            Self::Sql { context, source } => write!(f, "cleanup sql {context}: {source}"),
        }
    }
}

impl std::error::Error for CleanupError {}

fn sql(context: &'static str) -> impl Fn(Error) -> CleanupError {
    move |source| CleanupError::Sql { context, source }
}

/// A duplicate relation name or catalog key: another creator of the same
/// leaf committed first.
fn created_concurrently(error: &Error) -> bool {
    error
        .as_database_error()
        .and_then(|database| database.code())
        .is_some_and(|code| matches!(code.as_ref(), "42P07" | "23505"))
}

#[derive(Debug)]
pub struct Cleaner {
    pool: PgPool,
    limits: CleanupLimits,
    detach: Mutex<DetachWatch>,
}

impl Cleaner {
    pub fn new(pool: PgPool) -> Self {
        Self::with_pool(pool, CleanupLimits::PRODUCTION)
    }

    #[cfg(feature = "test-hooks")]
    pub fn with_limits(pool: PgPool, limits: CleanupLimits) -> Self {
        Self::with_pool(pool, limits)
    }

    fn with_pool(pool: PgPool, limits: CleanupLimits) -> Self {
        // The series exists from the start: a follower reports 0.
        detach_watch::publish(0.0);
        count_drop(false);
        Self {
            pool,
            limits,
            detach: Mutex::new(DetachWatch::default()),
        }
    }

    /// The staged leaf was looked at by the lock holder (or finalized).
    fn watch_detach(&self, pending: Option<DateTime<Utc>>) {
        let seconds = self
            .detach
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .observe(Instant::now(), pending);
        detach_watch::publish(seconds);
    }

    /// Cleanup is paused: the streak ends and 0 is reported.
    fn forget_detach(&self) {
        let seconds = self
            .detach
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .forget();
        detach_watch::publish(seconds);
    }

    /// Another host holds the lock: report 0 so a former leader's age does
    /// not outlive its leadership, but keep the streak.
    fn not_leader_detach(&self) {
        let seconds = self
            .detach
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .not_leader();
        detach_watch::publish(seconds);
    }

    /// Leader lock, one forward hour, then at most one drop. Pause skips the drop.
    pub async fn tick(&self) -> Result<Vec<CleanupEvent>, CleanupError> {
        // A failed acquire or lock leaves the value and the streak as they
        // were: the failure is reported as a failed step.
        let mut conn = self.pool.acquire().await.map_err(sql("acquire"))?;
        if !sql::try_lock(&mut conn).await.map_err(sql("lock"))? {
            self.not_leader_detach();
            return Err(CleanupError::NotLeader);
        }
        let result = self.tick_locked(&mut conn).await;
        let unlocked = sql::unlock(&mut conn).await.map_err(sql("unlock"));
        match (result, unlocked) {
            (Ok(events), Ok(())) => Ok(events),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
        }
    }

    /// Purge or break-glass of one hour. The SQL repeats the checks and ignores
    /// the flag as a bypass.
    pub async fn delete(
        &self,
        hour: DateTime<Utc>,
        organization_id: Option<uuid::Uuid>,
        break_glass: bool,
    ) -> Result<Deleted, CleanupError> {
        let mut conn = self.pool.acquire().await.map_err(sql("acquire"))?;
        if !sql::try_lock(&mut conn).await.map_err(sql("lock"))? {
            return Err(CleanupError::NotLeader);
        }
        let result = async {
            sql::timeouts_5s(&mut conn).await.map_err(sql("timeout"))?;
            sql::begin(&mut conn).await.map_err(sql("begin"))?;
            let deleted = sql::delete(&mut conn, hour, organization_id, break_glass).await;
            if deleted.is_err() {
                let _ = sql::rollback(&mut conn).await;
            } else {
                sql::commit(&mut conn).await.map_err(sql("commit"))?;
            }
            deleted.map_err(sql("delete"))
        }
        .await;
        let unlocked = sql::unlock(&mut conn).await.map_err(sql("unlock"));
        match (result, unlocked) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
        }
    }

    pub async fn count(&self, hour: DateTime<Utc>) -> Result<i64, CleanupError> {
        let mut conn = self.pool.acquire().await.map_err(sql("acquire"))?;
        if !sql::try_lock(&mut conn).await.map_err(sql("lock"))? {
            return Err(CleanupError::NotLeader);
        }
        let result = async {
            sql::timeouts_5s(&mut conn).await.map_err(sql("timeout"))?;
            sql::begin(&mut conn).await.map_err(sql("begin"))?;
            let count = sql::count(&mut conn, hour).await;
            if count.is_err() {
                let _ = sql::rollback(&mut conn).await;
            } else {
                sql::commit(&mut conn).await.map_err(sql("commit"))?;
            }
            count.map_err(sql("count"))
        }
        .await;
        let unlocked = sql::unlock(&mut conn).await.map_err(sql("unlock"));
        match (result, unlocked) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
        }
    }

    async fn tick_locked(
        &self,
        conn: &mut PgConnection,
    ) -> Result<Vec<CleanupEvent>, CleanupError> {
        sql::timeouts_5s(conn).await.map_err(sql("timeout"))?;
        let pause = sql::pause(conn).await.map_err(sql("pause"))?;
        let mut events = Vec::new();
        if let Some(since) = pause.paused_at {
            let age = pause.now - since;
            if age > TimeDelta::hours(24) {
                events.push(CleanupEvent::PausePage {
                    age_seconds: age.num_seconds(),
                });
            } else if age > TimeDelta::hours(6) {
                events.push(CleanupEvent::PauseAged {
                    age_seconds: age.num_seconds(),
                });
            }
        }
        let forward = floor_hour(pause.now) + TimeDelta::hours(1);
        match sql::create_event_leaf(conn, forward).await {
            Ok(_) => {}
            // The lifecycle created the same leaf at the same instant (they
            // run side by side): it exists now, the second call checks it.
            Err(error) if created_concurrently(&error) => {
                sql::create_event_leaf(conn, forward)
                    .await
                    .map_err(sql("create_leaf"))?;
            }
            Err(error) => return Err(sql("create_leaf")(error)),
        }
        events.push(CleanupEvent::ForwardPartition { hour: forward });
        if pause.paused_at.is_some() {
            // A pause holds FINALIZE back on purpose; it is alerted on its own.
            self.forget_detach();
            return Ok(events);
        }
        let staged = sql::staged(conn).await.map_err(sql("staged"))?;
        let pending_leaf = match staged.as_ref().is_some_and(|state| state.pending) {
            true => Some(self.pending_leaf(conn).await?),
            false => None,
        };
        self.watch_detach(pending_leaf);
        if staged.is_some() {
            events.extend(self.finish_staged(conn).await?);
            return Ok(events);
        }
        sql::begin(conn).await.map_err(sql("begin"))?;
        let found = sql::candidate(
            conn,
            self.limits.retention_seconds(),
            self.limits.accounted_bytes(),
        )
        .await
        .map_err(sql("candidate"));
        let candidate = match found {
            Ok(candidate) => candidate,
            Err(error) => {
                let _ = sql::rollback(conn).await;
                return Err(error);
            }
        };
        let _ = candidate.replay;
        let Some(hour) = candidate.hour else {
            sql::rollback(conn).await.map_err(sql("rollback"))?;
            if candidate.verdict != "retained" {
                events.push(CleanupEvent::Denied {
                    reason: candidate.verdict,
                });
            }
            return Ok(events);
        };
        let staged = sql::stage(
            conn,
            hour,
            self.limits.retention_seconds(),
            self.limits.accounted_bytes(),
        )
        .await;
        let verdict = match staged {
            Ok(verdict) => verdict,
            Err(error) => {
                let _ = sql::rollback(conn).await;
                return Err(sql("stage")(error));
            }
        };
        if verdict != "ok_age" && verdict != "ok_replay" {
            sql::rollback(conn).await.map_err(sql("rollback"))?;
            events.push(CleanupEvent::Denied { reason: verdict });
            return Ok(events);
        }
        sql::commit(conn).await.map_err(sql("commit"))?;
        events.extend(self.finish_staged(conn).await?);
        Ok(events)
    }

    /// The hour of the staged leaf (the epoch when its comment is unreadable).
    async fn pending_leaf(&self, conn: &mut PgConnection) -> Result<DateTime<Utc>, CleanupError> {
        let hour = sql::staged_hour(conn).await.map_err(sql("staged_hour"))?;
        Ok(hour.unwrap_or(DateTime::UNIX_EPOCH))
    }

    async fn finish_staged(
        &self,
        conn: &mut PgConnection,
    ) -> Result<Vec<CleanupEvent>, CleanupError> {
        let state = sql::staged(conn).await.map_err(sql("staged"))?;
        let Some(state) = state else {
            return Ok(Vec::new());
        };
        let Some(hour) = sql::staged_hour(conn).await.map_err(sql("staged_hour"))? else {
            return Ok(vec![CleanupEvent::Denied {
                reason: "missing".to_owned(),
            }]);
        };
        sql::timeouts_detach(conn)
            .await
            .map_err(sql("detach_timeout"))?;
        let detached = if state.pending {
            sql::finalize(conn).await.map_err(sql("finalize"))
        } else if state.attached {
            sql::detach(conn).await.map_err(sql("detach"))
        } else {
            Ok(())
        };
        sql::timeouts_5s(conn).await.map_err(sql("timeout"))?;
        if state.pending {
            // FINALIZE may have waited minutes: the age is taken again.
            self.watch_detach(detached.is_err().then_some(hour));
        }
        detached?;
        sql::begin(conn).await.map_err(sql("begin"))?;
        let dropped = sql::drop_staged(
            conn,
            self.limits.retention_seconds(),
            self.limits.accounted_bytes(),
        )
        .await;
        let verdict = match dropped {
            Ok(verdict) => verdict,
            Err(error) => {
                let _ = sql::rollback(conn).await;
                return Err(sql("drop")(error));
            }
        };
        if verdict != "ok_age" && verdict != "ok_replay" {
            sql::rollback(conn).await.map_err(sql("rollback"))?;
            return Ok(vec![CleanupEvent::Denied { reason: verdict }]);
        }
        sql::commit(conn).await.map_err(sql("commit"))?;
        count_drop(is_byte_cap(&verdict));
        Ok(vec![CleanupEvent::Dropped {
            hour,
            replay: verdict == "ok_replay",
        }])
    }
}

/// Hours dropped because of the 8 GiB cap, not the 72 h age: the replay depth
/// was cut short on purpose. Zero from the start so the series exists.
/// The drop verdict of the 8 GiB path (`ok_replay`); `ok_age` is the 72 h rule.
fn is_byte_cap(verdict: &str) -> bool {
    verdict == "ok_replay"
}

fn count_drop(byte_cap: bool) {
    metrics::counter!("journal_cleanup_byte_cap_drops_total").increment(u64::from(byte_cap));
}

fn floor_hour(now: DateTime<Utc>) -> DateTime<Utc> {
    let seconds = now.timestamp().div_euclid(3600) * 3600;
    DateTime::from_timestamp(seconds, 0).expect("utc hour")
}

#[cfg(test)]
mod tests {
    use super::{Cleaner, CleanupError, count_drop, detach_watch, is_byte_cap};
    use crate::http::tests::recorder::CounterLog;
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use std::time::Duration;

    #[tokio::test]
    async fn a_failed_acquire_keeps_the_last_detach_age() {
        let recorder = CounterLog::default();
        let _local = metrics::set_default_local_recorder(&recorder);
        let options = PgConnectOptions::new().host("127.0.0.1").port(1);
        let pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(200))
            .connect_lazy_with(options);
        let cleaner = Cleaner::new(pool);
        let name = "journal_cleanup_detach_pending_seconds";
        assert_eq!(
            recorder.gauge(name),
            Some(0.0),
            "the series exists at start"
        );
        detach_watch::publish(1900.0);
        let result = cleaner.tick().await;
        assert!(
            matches!(
                result,
                Err(CleanupError::Sql {
                    context: "acquire",
                    ..
                })
            ),
            "{result:?}"
        );
        assert_eq!(
            recorder.gauge(name),
            Some(1900.0),
            "a failed acquire keeps the last value"
        );
    }

    #[test]
    fn only_the_replay_verdict_is_a_byte_cap_drop() {
        assert!(is_byte_cap("ok_replay"));
        assert!(!is_byte_cap("ok_age"));
        assert!(!is_byte_cap("denied"));
        assert!(!is_byte_cap(""));
    }

    #[test]
    fn only_a_byte_cap_drop_is_counted_and_the_series_starts_at_zero() {
        let recorder = CounterLog::default();
        let _local = metrics::set_default_local_recorder(&recorder);
        let name = "journal_cleanup_byte_cap_drops_total";
        count_drop(false);
        assert_eq!(recorder.total(name, &[]), 0);
        count_drop(true);
        count_drop(false);
        count_drop(true);
        assert_eq!(recorder.total(name, &[]), 2);
    }
}

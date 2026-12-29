//! Nightly retention through the dedicated address-blind cp_janitor identity,
//! including the quota mirror, notices and anomalies of ADR-0004 п. 11 (2-35)
//! the billing tables of 4-04 and the exports of 4-06.
use crate::auth::{AuthError, transaction::Tx};
use crate::export_store::{ExportObjectKey, ExportObjects};
use chrono::{DateTime, Months, NaiveDate, Timelike, Utc};
use metrilark_core::config::PostgresSettings;
use std::sync::Arc;
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(Clone)]
pub struct PgJanitor {
    pool: sqlx::PgPool,
    last_run: Arc<Mutex<Option<NaiveDate>>>,
    expiry_cursor: Arc<Mutex<Option<Uuid>>>,
    /// The `exports` bucket. Without it the night leaves keyless objects
    /// and the rows that still point at them for a janitor that has one.
    exports: Option<Arc<dyn ExportObjects>>,
}
impl std::fmt::Debug for PgJanitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgJanitor").finish_non_exhaustive()
    }
}
#[derive(Debug, Default, Clone, Copy)]
pub struct JanitorCounts {
    pub paused: bool,
    pub ran: bool,
    pub registrations: u64,
    pub expired_requests: u64,
    pub sessions: u64,
    pub tokens: u64,
    /// `api_read_token` rows revoked or expired 30 days ago or earlier (ADR-0013).
    pub read_tokens: u64,
    pub outbox: u64,
    pub suppression: u64,
    pub account_events: u64,
    pub expired_invitations: u64,
    pub invitation_addresses: u64,
    pub audit_events: u64,
    pub operator_events: u64,
    /// `quota_state` rows of windows older than the previous one; their
    /// `quota_state_project` rows go in the same transaction.
    pub quota_windows: u64,
    pub quota_notices: u64,
    pub quota_window_closes: u64,
    pub quota_anomalies: u64,
    pub quota_mirror_flushes: u64,
    /// `diagnostic_token` rows aged 24h past `expires_at`/`replaced_at` (3-06).
    pub diagnostic_tokens: u64,
    /// `ingest_outcome_hourly` rows with `hour_utc` older than 48 h (3-06 S6).
    pub ingest_outcome_hourly: u64,
    /// `ingest_outcome_flush` rows with `flushed_at` older than 7 days.
    pub ingest_outcome_flush: u64,
    /// `sdk_version_seen` rows with `last_seen_at` older than 30 days.
    pub sdk_version_seen: u64,
    /// `sdk_seen_flush` rows with `flushed_at` older than 7 days.
    pub sdk_seen_flush: u64,
    /// `webhook_inbox` rows processed 90 days ago or earlier (4-04).
    pub webhook_inbox: u64,
    /// Terminal `checkout` rows 90 days past `terminal_at`; pending stay.
    pub checkouts: u64,
    /// `provider_outbox` calls done or failed 30 days ago or earlier.
    pub provider_outbox: u64,
    /// `billing_rate` rows outside the one-hour rate window.
    pub billing_rate: u64,
    /// `billing_idempotency` keys 24 hours old (D-8).
    pub billing_idempotency: u64,
    /// `deleted` jobs whose `target_name` was nulled: every letter terminal.
    pub deletion_targets: u64,
    /// `ready` exports past `expires_at`: `expired`, key nulled (4-06).
    pub exports_expired: u64,
    /// `queued`/`running` exports created 24 h ago or earlier: `failed`.
    pub exports_timed_out: u64,
    /// Keyless export objects deleted from the bucket, `object_key` nulled.
    pub export_objects: u64,
    /// Export rows without an object 30 days past `finished_at`.
    pub exports_deleted: u64,
}
/// What the worker shows on `/metrics` after every poll (4-06 S20).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ExportGauges {
    /// `exports_stored_bytes`: `size_bytes` of the rows that hold an object.
    pub stored_bytes: i64,
    /// Seconds since the oldest keyless object lost its key; 0 when none.
    pub oldest_keyless_seconds: i64,
}
impl PgJanitor {
    pub fn new(settings: &PostgresSettings) -> Result<Self, AuthError> {
        if settings.user != "cp_janitor" {
            return Err(AuthError::InvalidInput);
        }
        Ok(Self {
            last_run: Arc::new(Mutex::new(None)),
            expiry_cursor: Arc::new(Mutex::new(None)),
            exports: None,
            pool: crate::postgres::lazy_pool(settings, "janitor_db")
                .map_err(|_| AuthError::Unavailable)?,
        })
    }
    /// The bucket whose keyless objects the night deletes.
    pub fn with_exports(self, exports: Arc<dyn ExportObjects>) -> Self {
        Self {
            exports: Some(exports),
            ..self
        }
    }
    pub fn probe(&self) -> crate::postgres::PostgresProbe {
        crate::postgres::PostgresProbe::new("control_db", self.pool.clone())
    }
    /// The worker may poll every minute; retention executes once in the
    /// 03:00–04:00 UTC nightly window. Pause/failure can retry in that window.
    /// A restart may repeat an idempotent pass; it never changes age cutoffs.
    pub async fn run_due(&self) -> Result<JanitorCounts, AuthError> {
        let row = sqlx::query!("/*cp:janitor_clock*/ SELECT now() AS server_now")
            .fetch_one(&self.pool)
            .await
            .map_err(AuthError::db)?;
        let now = row.server_now.ok_or(AuthError::Unavailable)?;
        self.run_due_at(now).await
    }
    async fn run_due_at(&self, now: DateTime<Utc>) -> Result<JanitorCounts, AuthError> {
        let expiry = self.expire_requests().await?;
        if expiry.paused {
            return Ok(expiry);
        }
        let mut last_run = self.last_run.lock().await;
        if !is_due(now, *last_run) {
            return Ok(expiry);
        }
        let result = self.run_at(now).await?;
        let result = JanitorCounts {
            expired_requests: expiry.expired_requests,
            ..result
        };
        if result.ran {
            *last_run = Some(now.date_naive())
        }
        Ok(result)
    }
    #[cfg(feature = "test-hooks")]
    pub async fn run_due_at_for_test(
        &self,
        now: DateTime<Utc>,
    ) -> Result<JanitorCounts, AuthError> {
        self.run_due_at(now).await
    }
    #[cfg(feature = "test-hooks")]
    pub async fn run_now_for_test(&self) -> Result<JanitorCounts, AuthError> {
        let row = sqlx::query!("/*cp:janitor_clock*/ SELECT now() AS server_now")
            .fetch_one(&self.pool)
            .await
            .map_err(AuthError::db)?;
        let expiry = self.expire_requests().await?;
        if expiry.paused {
            return Ok(expiry);
        }
        self.run_at(row.server_now.ok_or(AuthError::Unavailable)?)
            .await
    }
    #[cfg(feature = "test-hooks")]
    pub async fn run_at_for_test(&self, now: DateTime<Utc>) -> Result<JanitorCounts, AuthError> {
        self.run_at(now).await
    }
    async fn expire_requests(&self) -> Result<JanitorCounts, AuthError> {
        let mut cursor = self.expiry_cursor.lock().await;
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        if paused(&mut tx).await? {
            return Ok(JanitorCounts {
                paused: true,
                ..JanitorCounts::default()
            });
        }
        let after = cursor.unwrap_or(Uuid::nil());
        let requests=sqlx::query!("/*cp:janitor_expired_requests*/ SELECT id FROM public.registration_request WHERE expires_at<=now() AND id>$1 ORDER BY id LIMIT 1000",after).fetch_all(&mut *tx).await.map_err(AuthError::db)?;
        let last = requests.last().map(|r| r.id);
        let count = requests.len() as u64;
        for request in requests {
            sqlx::query!(
                "/*cp:janitor_registration_expire*/ SELECT public.registration_request_expire($1)",
                request.id
            )
            .execute(&mut *tx)
            .await
            .map_err(AuthError::db)?;
        }
        tx.commit().await.map_err(AuthError::db)?;
        *cursor = last;
        Ok(JanitorCounts {
            expired_requests: count,
            ..JanitorCounts::default()
        })
    }
    /// The short-lived rows in one transaction, then the batched sweeps. A pause
    /// seen anywhere stops the run; the next poll in the window repeats it.
    async fn run_at(&self, now: DateTime<Utc>) -> Result<JanitorCounts, AuthError> {
        let counts = self.expire_short_lived(now).await?;
        if counts.paused {
            return Ok(counts);
        }
        let counts = self.expire_billing(now, counts).await?;
        if counts.paused {
            return Ok(counts);
        }
        let counts = self.sweeps(now, counts).await?;
        if counts.paused {
            return Ok(counts);
        }
        self.export_retention(now, counts).await
    }
    /// The billing tables of 4-04, each by its own age, in one transaction:
    /// at most a day of webhooks, calls, rate rows and keys becomes due per
    /// night, so one statement per table stays short. Pending checkouts,
    /// unprocessed webhooks and pending or held calls have no terminal time
    /// and are never due: a quarantined (`held`) call waits for 4-07.
    async fn expire_billing(
        &self,
        now: DateTime<Utc>,
        counts: JanitorCounts,
    ) -> Result<JanitorCounts, AuthError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        if paused(&mut tx).await? {
            return Ok(JanitorCounts {
                paused: true,
                ran: false,
                ..counts
            });
        }
        let ninety = now - chrono::Duration::days(90);
        let thirty = now - chrono::Duration::days(30);
        let webhook_inbox=sqlx::query!("/*cp:janitor_webhook_inbox_delete*/ DELETE FROM public.webhook_inbox WHERE processed_at<=$1",ninety).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        // Keys go before checkouts: no key is left pointing at a deleted one.
        let billing_idempotency=sqlx::query!("/*cp:janitor_billing_idempotency_delete*/ DELETE FROM public.billing_idempotency WHERE created_at<=$1",now - chrono::Duration::hours(24)).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        let checkouts=sqlx::query!("/*cp:janitor_checkouts_delete*/ DELETE FROM public.checkout WHERE state<>'pending' AND terminal_at<=$1",ninety).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        let provider_outbox=sqlx::query!("/*cp:janitor_provider_outbox_delete*/ DELETE FROM public.provider_outbox WHERE state IN ('done','failed') AND done_at<=$1",thirty).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        let billing_rate=sqlx::query!("/*cp:janitor_billing_rate_delete*/ DELETE FROM public.billing_rate WHERE created_at<=$1",now - chrono::Duration::hours(1)).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        tx.commit().await.map_err(AuthError::db)?;
        Ok(JanitorCounts {
            webhook_inbox,
            checkouts,
            provider_outbox,
            billing_rate,
            billing_idempotency,
            ..counts
        })
    }
    async fn expire_short_lived(&self, now: DateTime<Utc>) -> Result<JanitorCounts, AuthError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        if paused(&mut tx).await? {
            return Ok(JanitorCounts {
                paused: true,
                ..JanitorCounts::default()
            });
        }
        let seven = now - chrono::Duration::days(7);
        let sessions=sqlx::query!("/*cp:janitor_sessions_delete*/ DELETE FROM public.auth_session WHERE revoked_at<=$1 OR idle_expires_at<=$1 OR absolute_expires_at<=$1",seven).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        sqlx::query!("/*cp:janitor_email_shred*/ UPDATE public.one_time_token SET new_email=NULL,new_email_canonical=NULL WHERE kind='email_change' AND expires_at<=$1",now).execute(&mut *tx).await.map_err(AuthError::db)?;
        let tokens=sqlx::query!("/*cp:janitor_tokens_delete*/ DELETE FROM public.one_time_token WHERE consumed_at<=$1 OR expires_at<=$1",seven).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        // The panel shows an ended read token for the same 30 days.
        let month = now - chrono::Duration::days(30);
        let read_tokens=sqlx::query!("/*cp:janitor_read_tokens_delete*/ DELETE FROM public.api_read_token WHERE revoked_at<=$1 OR expires_at<=$1",month).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        let cutoff = now - chrono::Duration::hours(48);
        let outbox=sqlx::query!("/*cp:janitor_outbox_delete*/ DELETE FROM public.notification_outbox WHERE state IN ('sent','failed','cancelled') AND terminal_at<=$1",cutoff).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        let registrations=sqlx::query!("/*cp:janitor_requests_delete*/ DELETE FROM public.registration_request WHERE expires_at<=$1",seven).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        let suppression=sqlx::query!("/*cp:janitor_suppression_delete*/ DELETE FROM public.email_suppression WHERE expires_at<=$1",now).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        // At most 16 instance rows: one statement, no batches (ADR-0004 п. 11).
        let flushes=sqlx::query!("/*cp:janitor_quota_mirror_flush_delete*/ DELETE FROM public.quota_mirror_flush WHERE flushed_at<=$1",seven).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        // Age by replaced_at when set, else expires_at; never SELECT token_hash.
        let day = now - chrono::Duration::hours(24);
        let replaced=sqlx::query!("/*cp:janitor_diagnostic_tokens_replaced_delete*/ DELETE FROM public.diagnostic_token WHERE replaced_at<=$1",day).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        let expired=sqlx::query!("/*cp:janitor_diagnostic_tokens_expired_delete*/ DELETE FROM public.diagnostic_token WHERE replaced_at IS NULL AND expires_at<=$1",day).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        // 3-06 S6 night cleanup: outcome 48 h / flush 7 d / sdk seen 30 d / sdk flush 7 d.
        // Boundary: `<= cutoff` deletes the on-boundary row; never reads token_hash.
        let outcome_hourly_cutoff = now - chrono::Duration::hours(48);
        let outcome_hourly=sqlx::query!("/*cp:janitor_ingest_outcome_hourly_delete*/ DELETE FROM public.ingest_outcome_hourly WHERE hour_utc<=$1",outcome_hourly_cutoff).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        let outcome_flush=sqlx::query!("/*cp:janitor_ingest_outcome_flush_delete*/ DELETE FROM public.ingest_outcome_flush WHERE flushed_at<=$1",seven).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        let sdk_seen_cutoff = now - chrono::Duration::days(30);
        let sdk_seen=sqlx::query!("/*cp:janitor_sdk_version_seen_delete*/ DELETE FROM public.sdk_version_seen WHERE last_seen_at<=$1",sdk_seen_cutoff).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        let sdk_flush=sqlx::query!("/*cp:janitor_sdk_seen_flush_delete*/ DELETE FROM public.sdk_seen_flush WHERE flushed_at<=$1",seven).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        tx.commit().await.map_err(AuthError::db)?;
        Ok(JanitorCounts {
            ran: true,
            registrations,
            sessions,
            tokens,
            read_tokens,
            outbox,
            suppression,
            quota_mirror_flushes: flushes,
            diagnostic_tokens: replaced + expired,
            ingest_outcome_hourly: outcome_hourly,
            ingest_outcome_flush: outcome_flush,
            sdk_version_seen: sdk_seen,
            sdk_seen_flush: sdk_flush,
            ..JanitorCounts::default()
        })
    }
    async fn sweeps(
        &self,
        now: DateTime<Utc>,
        counts: JanitorCounts,
    ) -> Result<JanitorCounts, AuthError> {
        let mut done = [0u64; Sweep::ALL.len()];
        for (index, sweep) in Sweep::ALL.into_iter().enumerate() {
            match self.sweep(sweep, sweep.cutoff(now)).await? {
                Some(n) => done[index] = n,
                None => {
                    return Ok(JanitorCounts {
                        paused: true,
                        ran: false,
                        ..counts
                    });
                }
            }
        }
        let [
            expired_invitations,
            invitation_addresses,
            audit_events,
            account_events,
            operator_events,
            quota_windows,
            quota_notices,
            quota_window_closes,
            quota_anomalies,
            deletion_targets,
        ] = done;
        Ok(JanitorCounts {
            expired_invitations,
            invitation_addresses,
            audit_events,
            account_events,
            operator_events,
            quota_windows,
            quota_notices,
            quota_window_closes,
            quota_anomalies,
            deletion_targets,
            ..counts
        })
    }
    /// One sweep in batches of at most `BATCH` rows, each its own transaction
    /// that first looks at the pause. `None` when a pause stopped it.
    async fn sweep(&self, sweep: Sweep, cutoff: DateTime<Utc>) -> Result<Option<u64>, AuthError> {
        let mut after = Uuid::nil();
        let mut total = 0;
        loop {
            let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
            if paused(&mut tx).await? {
                return Ok(None);
            }
            let ids = sweep.batch(&mut tx, cutoff, after).await?;
            total += sweep.apply(&mut tx, &ids, cutoff).await?;
            tx.commit().await.map_err(AuthError::db)?;
            match ids.last() {
                Some(&last) if ids.len() as i64 == sweep.batch_size() => after = last,
                _ => return Ok(Some(total)),
            }
        }
    }
    /// Exports (ADR-0007 п. 9, D-6): expiry and the 24 h timeout in one
    /// transaction, then the objects of keyless rows, then the rows 30 days
    /// past `finished_at` that no longer point at an object.
    async fn export_retention(
        &self,
        now: DateTime<Utc>,
        counts: JanitorCounts,
    ) -> Result<JanitorCounts, AuthError> {
        let Some(counts) = self.expire_exports(now, counts).await? else {
            return Ok(halted(counts));
        };
        let export_objects = match &self.exports {
            Some(bucket) => match self.delete_export_objects(bucket.as_ref()).await? {
                Some(deleted) => deleted,
                None => return Ok(halted(counts)),
            },
            None => 0,
        };
        let counts = JanitorCounts {
            export_objects,
            ..counts
        };
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        if paused(&mut tx).await? {
            return Ok(halted(counts));
        }
        let month = now - chrono::Duration::days(30);
        let exports_deleted=sqlx::query!("/*cp:janitor_exports_delete*/ DELETE FROM public.export WHERE state IN ('expired','failed') AND object_key IS NULL AND finished_at<=$1",month).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        tx.commit().await.map_err(AuthError::db)?;
        Ok(JanitorCounts {
            exports_deleted,
            ..counts
        })
    }
    /// `ready` past `expires_at` loses its key; a job stuck 24 h is
    /// `timeout`, and its 30 days count from now. `None` under a pause.
    async fn expire_exports(
        &self,
        now: DateTime<Utc>,
        counts: JanitorCounts,
    ) -> Result<Option<JanitorCounts>, AuthError> {
        let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
        if paused(&mut tx).await? {
            return Ok(None);
        }
        let exports_expired=sqlx::query!("/*cp:janitor_exports_expire*/ UPDATE public.export SET state='expired',enc_identity=NULL WHERE state='ready' AND expires_at<=$1",now).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        let day = now - chrono::Duration::hours(24);
        let exports_timed_out=sqlx::query!("/*cp:janitor_exports_timeout*/ UPDATE public.export SET state='failed',error_code='timeout',finished_at=now() WHERE state IN ('queued','running') AND created_at<=$1",day).execute(&mut *tx).await.map_err(AuthError::db)?.rows_affected();
        tx.commit().await.map_err(AuthError::db)?;
        Ok(Some(JanitorCounts {
            exports_expired,
            exports_timed_out,
            ..counts
        }))
    }
    /// Keyless objects (`expired`/`failed` rows that still hold `object_key`)
    /// in id batches: the object goes first, then the key it was stored
    /// under. The first bucket error ends tonight's pass: the bucket fails
    /// every object alike, and the overdue gauge shows what is left.
    /// `None` when a pause stopped it.
    async fn delete_export_objects(
        &self,
        bucket: &dyn ExportObjects,
    ) -> Result<Option<u64>, AuthError> {
        let mut after = Uuid::nil();
        let mut deleted = 0;
        loop {
            let mut tx = self.pool.begin().await.map_err(AuthError::db)?;
            if paused(&mut tx).await? {
                return Ok(None);
            }
            let rows=sqlx::query!("/*cp:janitor_export_objects*/ SELECT id,object_key FROM public.export WHERE state IN ('expired','failed') AND object_key IS NOT NULL AND id>$1 ORDER BY id LIMIT $2",after,BATCH).fetch_all(&mut *tx).await.map_err(AuthError::db)?;
            tx.commit().await.map_err(AuthError::db)?;
            for row in &rows {
                let Some(stored) = row.object_key.as_deref() else {
                    continue;
                };
                match self.delete_export_object(bucket, row.id, stored).await? {
                    ObjectPass::Deleted => deleted += 1,
                    ObjectPass::Skipped => {}
                    ObjectPass::Stop => return Ok(Some(deleted)),
                }
            }
            match rows.last() {
                Some(last) if rows.len() as i64 == BATCH => after = last.id,
                _ => return Ok(Some(deleted)),
            }
        }
    }
    async fn delete_export_object(
        &self,
        bucket: &dyn ExportObjects,
        id: Uuid,
        stored: &str,
    ) -> Result<ObjectPass, AuthError> {
        let Some(key) = export_object_key(id, stored) else {
            tracing::warn!(
                target: "metrilark_storage::janitor",
                code = "export_object_key_damaged",
                "export object key damaged; object left"
            );
            return Ok(ObjectPass::Skipped);
        };
        if let Err(error) = bucket.delete(&key).await {
            tracing::warn!(
                target: "metrilark_storage::janitor",
                code = "export_object_delete_failed",
                error = error.code(),
                "export object delete failed; objects left for the next night"
            );
            return Ok(ObjectPass::Stop);
        }
        sqlx::query!("/*cp:janitor_export_object_deleted*/ UPDATE public.export SET object_key=NULL WHERE id=$1 AND object_key=$2 AND state IN ('expired','failed')",id,stored).execute(&self.pool).await.map_err(AuthError::db)?;
        Ok(ObjectPass::Deleted)
    }
    /// Read-only, so it runs under a pause too. A keyless object lost its key
    /// at `expires_at` (or, expired early by a deletion, no later than now)
    /// or at `finished_at` of a failed job.
    pub async fn export_gauges(&self) -> Result<ExportGauges, AuthError> {
        let clock = sqlx::query!("/*cp:janitor_clock*/ SELECT now() AS server_now")
            .fetch_one(&self.pool)
            .await
            .map_err(AuthError::db)?;
        let now = clock.server_now.ok_or(AuthError::Unavailable)?;
        let rows=sqlx::query!("/*cp:janitor_export_gauges*/ SELECT state,size_bytes,expires_at,finished_at,created_at FROM public.export WHERE object_key IS NOT NULL").fetch_all(&self.pool).await.map_err(AuthError::db)?;
        let mut gauges = ExportGauges::default();
        for row in rows {
            gauges.stored_bytes += row.size_bytes.unwrap_or(0);
            let since = match row.state.as_str() {
                "expired" => row.expires_at.map_or(now, |at| at.min(now)),
                "failed" => row.finished_at.unwrap_or(row.created_at),
                _ => continue,
            };
            let age = (now - since).num_seconds();
            gauges.oldest_keyless_seconds = gauges.oldest_keyless_seconds.max(age);
        }
        Ok(gauges)
    }
}

/// What one keyless object did to the pass.
enum ObjectPass {
    Deleted,
    /// A damaged key: the object stays, the overdue gauge shows it.
    Skipped,
    Stop,
}

/// The stored key, only in the exact D-13 shape and only for this export:
/// a damaged row never addresses another export's object.
fn export_object_key(id: Uuid, stored: &str) -> Option<ExportObjectKey> {
    let key = ExportObjectKey::from_stored(stored).ok()?;
    stored.ends_with(&format!("/{id}.age")).then_some(key)
}

fn halted(counts: JanitorCounts) -> JanitorCounts {
    JanitorCounts {
        paused: true,
        ran: false,
        ..counts
    }
}

async fn paused(tx: &mut Tx<'_>) -> Result<bool, AuthError> {
    Ok(!sqlx::query!("/*cp:janitor_pause*/ SELECT job FROM public.maintenance_pause WHERE job IN ('retention','all')").fetch_all(&mut **tx).await.map_err(AuthError::db)?.is_empty())
}

/// Rows one sweep transaction touches: locks stay short and each COMMIT
/// bounds its WAL.
const BATCH: i64 = 500;
/// Organizations or projects one quota sweep transaction takes: each brings
/// all of its old rows, so the batch is smaller than a row batch.
const KEY_BATCH: i64 = 100;
/// The mirror keeps the current and the previous quota window (ADR-0004
/// п. 11). A calendar previous window starts less than 62 days ago, a trial
/// window lasts 30 days, so a window that started 62 days ago or earlier is
/// older than the previous one for every organization. The same 62 days keep
/// `journal.quota_usage` (metering R4–R7).
pub(crate) const QUOTA_WINDOW_DAYS: i64 = 62;
/// How far back the nightly name scrub of finished deletion jobs reaches.
const DELETION_TARGET_DAYS: i64 = 60;

/// Long-retention cleanups of ADR-0008 п. 1. Each is idempotent: it only
/// closes, nulls or deletes, and its predicate is re-checked on the rows it
/// touches.
#[derive(Debug, Clone, Copy)]
enum Sweep {
    /// Pending invitations past `expires_at` that no write of their
    /// organization has expired yet: the same `expired` and `closed_at =
    /// expires_at` as the tenancy write, so the address scrub below starts its
    /// 30 days for them too. It runs first, so one night closes and scrubs an
    /// invitation that expired more than 30 days ago. Server clock, as on the
    /// tenancy path: a skewed `now` never closes a live invitation. Rows a
    /// tenancy write or the mail worker holds are skipped, never waited on;
    /// that writer expires them itself or the next night does. Tokens and
    /// letters stay: acceptance and the mail worker refuse an expired
    /// invitation, and the token cleanup deletes the tokens by their expiry.
    InvitationExpiry,
    /// The invitee's address, 30 days after acceptance, revocation or expiry.
    /// cp_janitor cannot read addresses, so it cannot skip rows it already
    /// nulled: it nulls them again (NULL to NULL changes no index key). Limit
    /// retries to closings 30–90 days ago; an outage over 60 days requires a
    /// manual catch-up scrub of older rows before nightly operation resumes.
    InvitationAddresses,
    /// The three journals after 13 months (ADR-0003 п. 14).
    AuditEvents,
    AccountEvents,
    OperatorEvents,
    /// `quota_state` with its `quota_state_project` rows, by organization:
    /// windows older than the previous one (2-35).
    QuotaWindows,
    /// `quota_notice` rows of the same old windows, by organization.
    QuotaNotices,
    /// Closed paid window snapshots 13 months after the window ended.
    QuotaWindowCloses,
    /// Detector rows 13 months after their hour, by project.
    QuotaAnomalies,
    /// The name in the «deleted» letter, once every letter of the job is
    /// terminal (ADR-0007 п. 12). As with addresses, cp_janitor cannot read
    /// the name and nulls it again; retries cover jobs completed in the last
    /// 60 days, so a letter still open after that keeps its name.
    DeletionTargets,
}
impl Sweep {
    const ALL: [Sweep; 10] = [
        Sweep::InvitationExpiry,
        Sweep::InvitationAddresses,
        Sweep::AuditEvents,
        Sweep::AccountEvents,
        Sweep::OperatorEvents,
        Sweep::QuotaWindows,
        Sweep::QuotaNotices,
        Sweep::QuotaWindowCloses,
        Sweep::QuotaAnomalies,
        Sweep::DeletionTargets,
    ];
    fn cutoff(self, now: DateTime<Utc>) -> DateTime<Utc> {
        match self {
            // Unused: the expiry reads the server clock.
            Sweep::InvitationExpiry => now,
            Sweep::InvitationAddresses => now - chrono::Duration::days(30),
            // The start of the retry window, not an age.
            Sweep::DeletionTargets => now - chrono::Duration::days(DELETION_TARGET_DAYS),
            Sweep::QuotaWindows | Sweep::QuotaNotices => {
                now - chrono::Duration::days(QUOTA_WINDOW_DAYS)
            }
            _ => now
                .checked_sub_months(Months::new(13))
                .unwrap_or(DateTime::<Utc>::MIN_UTC),
        }
    }
    fn batch_size(self) -> i64 {
        match self {
            Sweep::QuotaWindows
            | Sweep::QuotaNotices
            | Sweep::QuotaWindowCloses
            | Sweep::QuotaAnomalies => KEY_BATCH,
            _ => BATCH,
        }
    }
    /// The next ids past `after`, in id order (uuidv7: oldest first).
    async fn batch(
        self,
        tx: &mut Tx<'_>,
        cutoff: DateTime<Utc>,
        after: Uuid,
    ) -> Result<Vec<Uuid>, AuthError> {
        let ids = match self {
            Sweep::InvitationExpiry => sqlx::query!("/*cp:janitor_invitations_due*/ SELECT id FROM public.invitation WHERE state='pending' AND expires_at<=now() AND id>$1 ORDER BY id LIMIT $2 FOR NO KEY UPDATE SKIP LOCKED",after,BATCH).fetch_all(&mut **tx).await.map_err(AuthError::db)?.into_iter().map(|r| r.id).collect(),
            Sweep::InvitationAddresses => sqlx::query!("/*cp:janitor_invitations_closed*/ SELECT id FROM public.invitation WHERE state IN ('accepted','expired','revoked') AND closed_at>=$1::timestamptz-interval '60 days' AND closed_at<=$1 AND id>$2 ORDER BY id LIMIT $3",cutoff,after,BATCH).fetch_all(&mut **tx).await.map_err(AuthError::db)?.into_iter().map(|r| r.id).collect(),
            Sweep::AuditEvents => sqlx::query!("/*cp:janitor_audit_events_old*/ SELECT id FROM public.audit_event WHERE at<=$1 AND id>$2 ORDER BY id LIMIT $3",cutoff,after,BATCH).fetch_all(&mut **tx).await.map_err(AuthError::db)?.into_iter().map(|r| r.id).collect(),
            Sweep::AccountEvents => sqlx::query!("/*cp:janitor_account_events_old*/ SELECT id FROM public.account_event WHERE at<=$1 AND id>$2 ORDER BY id LIMIT $3",cutoff,after,BATCH).fetch_all(&mut **tx).await.map_err(AuthError::db)?.into_iter().map(|r| r.id).collect(),
            Sweep::OperatorEvents => sqlx::query!("/*cp:janitor_operator_events_old*/ SELECT id FROM public.operator_event WHERE at<=$1 AND id>$2 ORDER BY id LIMIT $3",cutoff,after,BATCH).fetch_all(&mut **tx).await.map_err(AuthError::db)?.into_iter().map(|r| r.id).collect(),
            Sweep::QuotaWindows => sqlx::query!("/*cp:janitor_quota_windows_old*/ SELECT DISTINCT organization_id FROM public.quota_state WHERE window_start<=$1 AND organization_id>$2 ORDER BY organization_id LIMIT $3",cutoff,after,KEY_BATCH).fetch_all(&mut **tx).await.map_err(AuthError::db)?.into_iter().map(|r| r.organization_id).collect(),
            Sweep::QuotaNotices => sqlx::query!("/*cp:janitor_quota_notices_old*/ SELECT DISTINCT organization_id FROM public.quota_notice WHERE window_start<=$1 AND organization_id>$2 ORDER BY organization_id LIMIT $3",cutoff,after,KEY_BATCH).fetch_all(&mut **tx).await.map_err(AuthError::db)?.into_iter().map(|r| r.organization_id).collect(),
            Sweep::QuotaWindowCloses => sqlx::query!("/*cp:janitor_quota_window_closes_old*/ SELECT DISTINCT organization_id FROM public.quota_window_close WHERE window_end<=$1 AND organization_id>$2 ORDER BY organization_id LIMIT $3",cutoff,after,KEY_BATCH).fetch_all(&mut **tx).await.map_err(AuthError::db)?.into_iter().map(|r| r.organization_id).collect(),
            Sweep::DeletionTargets => sqlx::query!("/*cp:janitor_deletion_jobs_done*/ SELECT id FROM public.deletion_job WHERE state='deleted' AND completed_at>=$1 AND id>$2 ORDER BY id LIMIT $3",cutoff,after,BATCH).fetch_all(&mut **tx).await.map_err(AuthError::db)?.into_iter().map(|r| r.id).collect(),
            Sweep::QuotaAnomalies => sqlx::query!("/*cp:janitor_quota_anomalies_old*/ SELECT DISTINCT project_id FROM public.quota_anomaly WHERE hour_utc<=$1 AND project_id>$2 ORDER BY project_id LIMIT $3",cutoff,after,KEY_BATCH).fetch_all(&mut **tx).await.map_err(AuthError::db)?.into_iter().map(|r| r.project_id).collect(),
        };
        Ok(ids)
    }
    async fn apply(
        self,
        tx: &mut Tx<'_>,
        ids: &[Uuid],
        cutoff: DateTime<Utc>,
    ) -> Result<u64, AuthError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let done = match self {
            Sweep::InvitationExpiry => sqlx::query!("/*cp:janitor_invitations_expire*/ UPDATE public.invitation SET state='expired',closed_at=expires_at WHERE id=ANY($1) AND state='pending' AND expires_at<=now()",ids).execute(&mut **tx).await,
            Sweep::InvitationAddresses => sqlx::query!("/*cp:janitor_invitation_scrub*/ UPDATE public.invitation SET email=NULL,email_canonical=NULL WHERE id=ANY($1) AND closed_at>=$2::timestamptz-interval '60 days' AND closed_at<=$2",ids,cutoff).execute(&mut **tx).await,
            Sweep::AuditEvents => sqlx::query!("/*cp:janitor_audit_events_delete*/ DELETE FROM public.audit_event WHERE id=ANY($1) AND at<=$2",ids,cutoff).execute(&mut **tx).await,
            Sweep::AccountEvents => sqlx::query!("/*cp:janitor_account_events_delete*/ DELETE FROM public.account_event WHERE id=ANY($1) AND at<=$2",ids,cutoff).execute(&mut **tx).await,
            Sweep::OperatorEvents => sqlx::query!("/*cp:janitor_operator_events_delete*/ DELETE FROM public.operator_event WHERE id=ANY($1) AND at<=$2",ids,cutoff).execute(&mut **tx).await,
            // The project rows reference their window row: they go first.
            Sweep::QuotaWindows => {
                sqlx::query!("/*cp:janitor_quota_state_projects_delete*/ DELETE FROM public.quota_state_project WHERE organization_id=ANY($1) AND window_start<=$2",ids,cutoff).execute(&mut **tx).await.map_err(AuthError::db)?;
                sqlx::query!("/*cp:janitor_quota_states_delete*/ DELETE FROM public.quota_state WHERE organization_id=ANY($1) AND window_start<=$2",ids,cutoff).execute(&mut **tx).await
            }
            Sweep::QuotaNotices => sqlx::query!("/*cp:janitor_quota_notices_delete*/ DELETE FROM public.quota_notice WHERE organization_id=ANY($1) AND window_start<=$2",ids,cutoff).execute(&mut **tx).await,
            Sweep::QuotaWindowCloses => sqlx::query!("/*cp:janitor_quota_window_closes_delete*/ DELETE FROM public.quota_window_close WHERE organization_id=ANY($1) AND window_end<=$2",ids,cutoff).execute(&mut **tx).await,
            Sweep::QuotaAnomalies => sqlx::query!("/*cp:janitor_quota_anomalies_delete*/ DELETE FROM public.quota_anomaly WHERE project_id=ANY($1) AND hour_utc<=$2",ids,cutoff).execute(&mut **tx).await,
            Sweep::DeletionTargets => return clear_deletion_targets(tx, ids).await,
        };
        Ok(done.map_err(AuthError::db)?.rows_affected())
    }
}

/// Jobs without an open letter lose the name. Letters of a job are queued
/// in the transaction that makes it `deleted` and only move towards a
/// terminal state, so the read below cannot go stale in the job's favour.
async fn clear_deletion_targets(tx: &mut Tx<'_>, ids: &[Uuid]) -> Result<u64, AuthError> {
    let open=sqlx::query!("/*cp:janitor_deletion_letters_open*/ SELECT deletion_job_id FROM public.notification_outbox WHERE deletion_job_id=ANY($1) AND state NOT IN ('sent','failed','cancelled')",ids).fetch_all(&mut **tx).await.map_err(AuthError::db)?;
    let open: Vec<Uuid> = open.into_iter().filter_map(|r| r.deletion_job_id).collect();
    let done: Vec<Uuid> = ids
        .iter()
        .copied()
        .filter(|id| !open.contains(id))
        .collect();
    let cleared=sqlx::query!("/*cp:janitor_deletion_target_clear*/ UPDATE public.deletion_job SET target_name=NULL WHERE id=ANY($1) AND state='deleted'",&done).execute(&mut **tx).await.map_err(AuthError::db)?;
    Ok(cleared.rows_affected())
}

fn is_due(now: DateTime<Utc>, last: Option<NaiveDate>) -> bool {
    now.hour() == 3 && last != Some(now.date_naive())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nightly_window_has_exact_utc_boundaries_and_calendar_marker() {
        let date = NaiveDate::from_ymd_opt(2026, 11, 13).expect("date");
        let at = |h, m, s| date.and_hms_opt(h, m, s).expect("time").and_utc();
        assert!(!is_due(at(2, 59, 59), None));
        assert!(is_due(at(3, 0, 0), None));
        assert!(is_due(at(3, 59, 59), None));
        assert!(!is_due(at(4, 0, 0), None));
        assert!(!is_due(at(3, 0, 0), Some(date)));
        assert!(is_due(
            at(3, 0, 0),
            Some(date.pred_opt().expect("yesterday"))
        ));
    }
}

//! The only CP seed reader: one quota_seed invocation, on a separate cp_ingest session.
use std::future::Future;

use super::stream::{Record, encode};
use super::types::{Closed, Cursor, LedgerRow, Origin, Position, QuotaKey, QuotaRow};
use chrono::{DateTime, Timelike, Utc};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use sqlx::PgPool;
use sqlx::Row as _;
use std::collections::VecDeque;
use std::time::Duration;

/// Client-side bound also covers a peer that never sends a response.
pub(crate) async fn bounded<T>(
    duration: Duration,
    future: impl std::future::Future<Output = Result<T, Closed>>,
) -> Result<T, Closed> {
    tokio::time::timeout(duration, future)
        .await
        .map_err(|_| Closed::CpUnavailable)?
}

pub const CP_RETRY_INTERVAL: Duration = Duration::from_secs(10);
/// A seed scans current windows rather than the request cache's indexed key.
/// Thirty seconds bounds that scan while leaving cp_ingest's 1s default intact.
pub const CP_STATEMENT_TIMEOUT: Duration = Duration::from_secs(30);
// Leave room for the server's 57014 response so its non-retryable statement
// cancellation wins over the client watchdog when the peer still responds.
pub(crate) const CP_READ_TIMEOUT: Duration = Duration::from_secs(40);

/// A producer that has waited this long for the CP emits a paging event.
pub const CP_WAIT_PAGE_AFTER: Duration = Duration::from_secs(300);

/// One CP snapshot per attempt. A `CpUnavailable` from any method abandons
/// that attempt; the next attempt starts again with [`Self::ready`].
pub trait SeedControlPlane {
    /// A fresh cp_ingest session for a new attempt; drops any earlier one.
    fn ready(&mut self) -> impl Future<Output = Result<(), Closed>> + Send;
    /// Opens the single `quota_seed()` snapshot of this attempt.
    fn start(&mut self, expected: Cursor) -> impl Future<Output = Result<(), Closed>> + Send;
    fn next(&mut self) -> impl Future<Output = Result<Option<LedgerRow>, Closed>> + Send;
    /// Ends this attempt's session, and with it any open snapshot.
    fn release(&mut self);
}

/// Sixty attempts with ten seconds of backoff after a transient failure.
/// Connection/session readiness is bounded by ten seconds, each snapshot
/// start/page by forty seconds. Repeated stalls therefore take longer than
/// immediate failures; both page after five minutes. No slot is taken before
/// a complete snapshot, and 4-07 may run the phase again after exhaustion.
pub const CP_MAX_ATTEMPTS: u32 = 60;

fn cp_error(error: &sqlx::Error) -> Closed {
    classify(
        error
            .as_database_error()
            .and_then(|database| database.code())
            .as_deref(),
    )
}

/// Lost connections, shutdown and exhausted connections mean the CP was
/// unavailable for this attempt. A cancelled statement (57014: our own 30 s
/// timeout or an operator) and out of memory (53200) would repeat: closed.
pub(crate) fn classify(sqlstate: Option<&str>) -> Closed {
    match sqlstate {
        None => Closed::CpUnavailable,
        Some("57014") => Closed::CpStatementAborted,
        Some("53200") => Closed::Database,
        Some(code)
            if ["08", "53", "57"]
                .iter()
                .any(|class| code.starts_with(class)) =>
        {
            Closed::CpUnavailable
        }
        Some(_) => Closed::Database,
    }
}

#[derive(Debug)]
pub struct PgSeedControlPlane {
    pool: PgPool,
    connection: Option<PgConnection>,
    expected: Option<Cursor>,
    rows: VecDeque<LedgerRow>,
    complete: bool,
}

impl PgSeedControlPlane {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            connection: None,
            expected: None,
            rows: VecDeque::new(),
            complete: false,
        }
    }
    async fn page(&mut self) -> Result<(), Closed> {
        let connection = self.connection.as_mut().ok_or(Closed::Session)?;
        let rows = sqlx::query("FETCH FORWARD 512 FROM metrilark_quota_seed")
            .fetch_all(&mut *connection)
            .await
            .map_err(|error| cp_error(&error))?;
        if rows.is_empty() {
            sqlx::query("COMMIT")
                .execute(&mut *connection)
                .await
                .map_err(|error| cp_error(&error))?;
            self.complete = true;
            return Ok(());
        }
        for row in rows {
            let origin = Origin {
                dataset_id: row.try_get(0).map_err(|_| Closed::Provenance)?,
                activation_id: row.try_get(1).map_err(|_| Closed::Provenance)?,
                epoch: row.try_get(2).map_err(|_| Closed::Provenance)?,
            };
            let txid: Option<i64> = row.try_get(3).map_err(|_| Closed::Provenance)?;
            let seq: Option<i64> = row.try_get(4).map_err(|_| Closed::Provenance)?;
            let position = match (txid, seq) {
                (None, None) => None,
                (Some(txid), Some(seq)) => Some(Position {
                    txid: u64::try_from(txid).map_err(|_| Closed::Provenance)?,
                    seq,
                }),
                _ => return Err(Closed::Provenance),
            };
            let cursor = Cursor { origin, position };
            cursor.validate()?;
            if Some(cursor) != self.expected {
                return Err(Closed::FinalReceipt);
            }
            let organization_id: Option<uuid::Uuid> =
                row.try_get(6).map_err(|_| Closed::Dimensions)?;
            if organization_id.is_none() {
                if row
                    .try_get::<Option<DateTime<Utc>>, _>(7)
                    .map_err(|_| Closed::Envelope)?
                    .is_some()
                    || row
                        .try_get::<Option<uuid::Uuid>, _>(8)
                        .map_err(|_| Closed::Envelope)?
                        .is_some()
                    || row
                        .try_get::<Option<uuid::Uuid>, _>(9)
                        .map_err(|_| Closed::Envelope)?
                        .is_some()
                    || row
                        .try_get::<Option<String>, _>(10)
                        .map_err(|_| Closed::Envelope)?
                        .is_some()
                    || row
                        .try_get::<Option<String>, _>(11)
                        .map_err(|_| Closed::Envelope)?
                        .is_some()
                    || row
                        .try_get::<Option<String>, _>(12)
                        .map_err(|_| Closed::Envelope)?
                        .is_some()
                    || row
                        .try_get::<Option<i64>, _>(13)
                        .map_err(|_| Closed::Envelope)?
                        .is_some()
                {
                    return Err(Closed::Envelope);
                }
                continue;
            }
            let window_start: DateTime<Utc> = row.try_get(7).map_err(|_| Closed::Dimensions)?;
            let hour = window_start
                .with_minute(0)
                .and_then(|v| v.with_second(0))
                .and_then(|v| v.with_nanosecond(0))
                .ok_or(Closed::Dimensions)?;
            let key = QuotaKey {
                organization_id: organization_id.ok_or(Closed::Dimensions)?,
                project_id: row.try_get(8).map_err(|_| Closed::Dimensions)?,
                env_kind: match row.try_get::<&str, _>(10).map_err(|_| Closed::Dimensions)? {
                    "production" => 1,
                    "staging" => 2,
                    _ => return Err(Closed::Dimensions),
                },
                source_class: match row.try_get::<&str, _>(11).map_err(|_| Closed::Dimensions)? {
                    "public_browser" => 1,
                    "trusted_server" => 2,
                    _ => return Err(Closed::Dimensions),
                },
                bill_class: match row.try_get::<&str, _>(12).map_err(|_| Closed::Dimensions)? {
                    "billable" => 1,
                    "bot" => 2,
                    "diagnostic" => 3,
                    _ => return Err(Closed::Dimensions),
                },
                hour,
            };
            key.validate()?;
            let count = row.try_get(13).map_err(|_| Closed::Dimensions)?;
            self.rows.push_back(LedgerRow {
                environment_id: row.try_get(9).map_err(|_| Closed::Dimensions)?,
                window_start,
                quota: QuotaRow { key, count },
            });
        }
        Ok(())
    }
}

impl SeedControlPlane for PgSeedControlPlane {
    async fn ready(&mut self) -> Result<(), Closed> {
        // An earlier attempt's session is normally released already; dropping
        // it here too ends any snapshot it still holds on the CP.
        self.connection = None;
        self.expected = None;
        self.rows.clear();
        self.complete = false;
        if self.pool.is_closed() {
            return Err(Closed::Session);
        }
        let mut connection = tokio::time::timeout(CP_RETRY_INTERVAL, self.pool.acquire())
            .await
            .map_err(|_| Closed::CpUnavailable)?
            .map_err(|_| Closed::CpUnavailable)?
            .detach();
        let row = sqlx::query("SELECT session_user::text")
            .fetch_one(&mut connection)
            .await
            .map_err(|_| Closed::CpUnavailable)?;
        if row.try_get::<String, _>(0).map_err(|_| Closed::Session)? != "cp_ingest" {
            return Err(Closed::Session);
        }
        self.connection = Some(connection);
        Ok(())
    }
    async fn start(&mut self, expected: Cursor) -> Result<(), Closed> {
        expected.validate()?;
        if self.expected.is_some() {
            return Err(Closed::Conflict);
        }
        self.expected = Some(expected);
        let connection = self.connection.as_mut().ok_or(Closed::Session)?;
        sqlx::query("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *connection)
            .await
            .map_err(|error| cp_error(&error))?;
        sqlx::query("SET LOCAL statement_timeout = '30s'")
            .execute(&mut *connection)
            .await
            .map_err(|error| cp_error(&error))?;
        sqlx::query("DECLARE metrilark_quota_seed NO SCROLL CURSOR FOR SELECT dataset_id,activation_id,epoch,txid,seq,sealed_until,organization_id,window_start,project_id,environment_id,env_kind,source_class,bill_class,units FROM public.quota_seed()")
            .execute(&mut *connection).await.map_err(|error| cp_error(&error))?;
        self.page().await?;
        // quota_seed returns no row at all only without a ledger_cursor. A seed
        // runs only after a restore, when the 3-03 ledger exists: closed.
        if self.complete {
            return Err(Closed::LedgerCursorMissing);
        }
        Ok(())
    }
    async fn next(&mut self) -> Result<Option<LedgerRow>, Closed> {
        loop {
            if let Some(row) = self.rows.pop_front() {
                return Ok(Some(row));
            }
            if self.complete {
                return Ok(None);
            }
            self.page().await?;
        }
    }
    fn release(&mut self) {
        // Dropping the detached connection closes it; the CP rolls back.
        self.connection = None;
        self.expected = None;
        self.rows.clear();
        self.complete = false;
    }
}

#[cfg(feature = "test-hooks")]
impl PgSeedControlPlane {
    pub async fn session_contract(&mut self) -> Result<(String, String, String), Closed> {
        let connection = self.connection.as_mut().ok_or(Closed::Session)?;
        let row=sqlx::query("SELECT session_user::text,current_setting('statement_timeout'),current_setting('transaction_read_only')")
            .fetch_one(&mut *connection).await.map_err(|_| Closed::Database)?;
        Ok((
            row.try_get(0).map_err(|_| Closed::Session)?,
            row.try_get(1).map_err(|_| Closed::Session)?,
            row.try_get(2).map_err(|_| Closed::Session)?,
        ))
    }
}

/// Same canonical record encoding used by the immutable input and final receipt.
pub fn ledger_digest(rows: &[LedgerRow]) -> Result<[u8; 32], Closed> {
    let mut digest = Sha256::new();
    for row in rows {
        digest.update(encode(&Record::Ledger { row: row.clone() })?);
    }
    Ok(digest.finalize().into())
}

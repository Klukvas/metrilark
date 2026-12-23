//! Source and overlap readers share one journal REPEATABLE READ snapshot.
use super::sql;
use super::stream::{Record, SeedStream};
use super::types::{
    Closed, Cursor, Operation, Position, QuotaKey, QuotaRow, Receipt, RetainedRow, Scope,
};
use chrono::{DateTime, Duration, Timelike, Utc};
use sqlx::PgConnection;
use sqlx::Row as _;
use std::collections::{BTreeMap, VecDeque};

pub(crate) type Hourly = BTreeMap<QuotaKey, i64>;

/// Absence is evidence only within the retention guarantee. One hour of
/// margin keeps the lower bound conservative for complete UTC buckets.
pub(crate) fn retained_hours(scope: &Scope, clock: DateTime<Utc>) -> bool {
    let current_hour = clock
        .with_minute(0)
        .and_then(|v| v.with_second(0))
        .and_then(|v| v.with_nanosecond(0));
    scope.from_hour >= clock - Duration::hours(1487)
        && current_hour.is_some_and(|hour| scope.to_hour <= hour + Duration::hours(1))
}

pub(crate) struct SourceStream<'a> {
    pub connection: &'a mut PgConnection,
    pub operation: Operation,
    pub cursor: Cursor,
    pub snapshot: String,
    pub true_hourly: bool,
    pub ordinary: Option<Box<metrilark_metering::restore_capture::RecoverySeal>>,
    pub provenance: VecDeque<Record>,
    pub header_sent: bool,
    pub after: Option<QuotaKey>,
    pub rows: VecDeque<QuotaRow>,
    pub complete: bool,
}

impl SeedStream for SourceStream<'_> {
    async fn next(&mut self) -> Result<Option<Record>, Closed> {
        if !self.header_sent {
            self.header_sent = true;
            return Ok(Some(Record::Source {
                operation: self.operation.clone(),
                cursor: self.cursor,
                snapshot: self.snapshot.clone(),
                true_hourly: self.true_hourly,
                ordinary: self.ordinary.take(),
            }));
        }
        if let Some(record) = self.provenance.pop_front() {
            return Ok(Some(record));
        }
        if self.rows.is_empty() && !self.complete {
            let page = sql::quota_page(self.connection, &self.operation.scope, self.after.as_ref())
                .await?;
            self.complete = page.is_empty();
            self.rows = page.into();
        }
        let row = self.rows.pop_front();
        if let Some(row) = &row {
            self.after = Some(row.key.clone());
        }
        Ok(row.map(|row| Record::Quota { row }))
    }
    fn cursor(&self) -> Result<Cursor, Closed> {
        Ok(self.cursor)
    }
}

pub(crate) struct OverlapStream<'a> {
    pub connection: &'a mut PgConnection,
    pub operation: Operation,
    pub source: Receipt,
    pub snapshot: String,
    pub recaptured: Option<(String, [u8; 32])>,
    pub header_sent: bool,
    pub after: Option<Position>,
    pub rows: VecDeque<RetainedRow>,
    pub complete: bool,
    pub coverage: Option<Hourly>,
    pub retained: Hourly,
}

impl OverlapStream<'_> {
    async fn covered(&mut self, row: &RetainedRow) -> Result<(), Closed> {
        Cursor {
            origin: self.source.envelope.cursor.origin,
            position: Some(row.position),
        }
        .validate()?;
        if Some(row.position) > self.source.envelope.cursor.position {
            return Err(Closed::PendingOverlap);
        }
        let count = self
            .retained
            .get(&row.quota.key)
            .copied()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(Closed::Cap)?;
        // Both maps together stay comfortably below the eight-MiB stream buffer.
        if self
            .retained
            .len()
            .saturating_add(self.coverage.as_ref().map_or(0, Hourly::len))
            > 20_000
        {
            return Err(Closed::Cap);
        }
        let covered = if let Some(coverage) = &self.coverage {
            coverage.get(&row.quota.key).copied().unwrap_or(0)
        } else {
            let key = &row.quota.key;
            let value=sqlx::query("SELECT count FROM journal.quota_usage WHERE organization_id=$1 AND project_id=$2 AND env_kind=$3 AND source_class=$4 AND bill_class=$5 AND hour_utc=$6")
                .bind(key.organization_id).bind(key.project_id).bind(key.env_kind).bind(key.source_class).bind(key.bill_class).bind(key.hour)
                .fetch_optional(&mut *self.connection).await.map_err(|_|Closed::Database)?;
            match value {
                Some(value) => value.try_get::<i64, _>(0).map_err(|_| Closed::Dimensions)?,
                None => 0,
            }
        };
        if count > covered {
            return Err(Closed::Coverage);
        }
        self.retained.insert(row.quota.key.clone(), count);
        Ok(())
    }
}

impl SeedStream for OverlapStream<'_> {
    async fn next(&mut self) -> Result<Option<Record>, Closed> {
        if !self.header_sent {
            self.header_sent = true;
            if let Some((source_snapshot, source_sha256)) = &self.recaptured {
                return Ok(Some(Record::OverlapRecaptured {
                    operation: self.operation.clone(),
                    source: self.source.clone(),
                    source_snapshot: source_snapshot.clone(),
                    snapshot: self.snapshot.clone(),
                    source_sha256: *source_sha256,
                }));
            }
            return Ok(Some(Record::Overlap {
                operation: self.operation.clone(),
                source: self.source.clone(),
                snapshot: self.snapshot.clone(),
            }));
        }
        loop {
            if self.rows.is_empty() && !self.complete {
                let rows = sql::source_events(
                    self.connection,
                    self.after,
                    self.operation.source.frozen_cut.position,
                )
                .await?;
                self.complete = rows.is_empty();
                self.rows = rows.into();
            }
            let Some(row) = self.rows.pop_front() else {
                return Ok(None);
            };
            self.after = Some(row.position);
            if Some(row.position) > self.operation.source.frozen_cut.position {
                self.complete = true;
                self.rows.clear();
                return Ok(None);
            }
            if !self.operation.scope.contains(&row.quota.key) {
                if matches!(self.operation.scope.organization, super::OrganizationScope::One(id) if id!=row.quota.key.organization_id)
                    && row.quota.key.hour.checked_add_signed(Duration::hours(1))
                        == Some(self.operation.scope.to_hour)
                {
                    return Ok(Some(Record::OutsideOrganization {
                        position: row.position,
                    }));
                }
                continue;
            }
            self.covered(&row).await?;
            return Ok(Some(Record::Retained { row }));
        }
    }
    fn cursor(&self) -> Result<Cursor, Closed> {
        Ok(self.source.envelope.cursor)
    }
}

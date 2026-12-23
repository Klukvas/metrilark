//! Journal SQL for `quota_usage_hourly` (registered in `ledger_queries`).

use chrono::{DateTime, Timelike, Utc};
use sqlx::PgConnection;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::alerts::{AlertCooldownGate, record_hourly_unavailable};
use crate::hourly::{
    CoveredEvidence, HourlyError, HourlyEvidence, HourlyEvidenceRequest, HourlyRow,
    OrganizationScope, SourceCut, UnavailableEvidence, UnavailableReason,
};

/// Call ready `journal.quota_usage_hourly` under `ledger_journal`.
pub async fn fetch_hourly_evidence(
    conn: &mut PgConnection,
    request: HourlyEvidenceRequest,
) -> Result<HourlyEvidence, HourlyError> {
    let mut gate = AlertCooldownGate::coverage_reconcile();
    fetch_hourly_evidence_with_gate(conn, request, Utc::now(), &mut gate).await
}

/// Like [`fetch_hourly_evidence`] with an explicit alert cooldown gate.
pub async fn fetch_hourly_evidence_with_gate(
    conn: &mut PgConnection,
    request: HourlyEvidenceRequest,
    now: DateTime<Utc>,
    gate: &mut AlertCooldownGate,
) -> Result<HourlyEvidence, HourlyError> {
    let org = match request.organization_scope {
        OrganizationScope::All => None,
        OrganizationScope::One(id) => Some(id),
    };
    // One-line sqlx::query("…") without a trailing comma: cp_source_checks.
    // Classify 22P02 via as_database_error(); sqlx::Error::Variant is not
    // allowed outside the journal migrator (cp_source_checks).
    #[rustfmt::skip]
    let rows = match sqlx::query("SELECT evidence_kind, unavailable_reason, organization_scope_kind, organization_scope_id, source_dataset_id, source_activation_id, source_epoch, cut_txid::text, cut_seq, source_snapshot_id, scope_from, scope_to, organization_id, project_id, env_kind, source_class, hour_utc, billable, diagnostic FROM journal.quota_usage_hourly($1, $2, $3)")
    .bind(request.from_hour)
    .bind(request.to_hour)
    .bind(org)
    .fetch_all(&mut *conn)
    .await
    {
        Ok(rows) => rows,
        Err(error)
            if error
                .as_database_error()
                .and_then(|err| err.code())
                .as_deref()
                == Some("22P02") =>
        {
            return Err(HourlyError::InvalidInterval);
        }
        Err(error) => return Err(error.into()),
    };

    let evidence = hourly_evidence_from_rows(request, &rows)?;
    if let HourlyEvidence::Unavailable(unavailable) = &evidence {
        record_hourly_unavailable(&unavailable.request, &unavailable.reason, now, gate);
    }
    Ok(evidence)
}

/// The SQL function echoes the scope even on an unavailable result. The
/// nullable organization_id of a header is not the organization scope.
struct Scope<'a> {
    kind: &'a str,
    id: Option<Uuid>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
}

impl<'a> Scope<'a> {
    fn read(row: &'a PgRow) -> Result<Self, HourlyError> {
        Ok(Self {
            kind: row.try_get("organization_scope_kind")?,
            id: row.try_get("organization_scope_id")?,
            from: row.try_get("scope_from")?,
            to: row.try_get("scope_to")?,
        })
    }

    fn check(&self, request: &HourlyEvidenceRequest) -> Result<(), HourlyError> {
        let expected = match request.organization_scope {
            OrganizationScope::All => ("All", None),
            OrganizationScope::One(id) => ("One", Some(id)),
        };
        if (self.kind, self.id) != expected
            || self.from != request.from_hour
            || self.to != request.to_hour
        {
            return Err(HourlyError::UnexpectedShape);
        }
        Ok(())
    }

    fn contains(&self, organization: Uuid, hour: DateTime<Utc>) -> bool {
        self.id.is_none_or(|id| id == organization)
            && self.from <= hour
            && hour < self.to
            && hour.minute() == 0
            && hour.second() == 0
            && hour.nanosecond() == 0
    }
}

fn read_cut(row: &PgRow) -> Result<SourceCut, HourlyError> {
    Ok(SourceCut {
        dataset_id: row.try_get("source_dataset_id")?,
        activation_id: row.try_get("source_activation_id")?,
        epoch: row.try_get("source_epoch")?,
        txid: row
            .try_get::<Option<&str>, _>("cut_txid")?
            .map(|t| t.parse().map_err(|_| HourlyError::UnexpectedShape))
            .transpose()?,
        seq: row.try_get("cut_seq")?,
    })
}

fn same_origin(request: &HourlyEvidenceRequest, cut: &SourceCut) -> bool {
    // The daily job discovers the active origin. Restore binds all three fields.
    let discover = matches!(request.organization_scope, OrganizationScope::One(_))
        && request.dataset_id.is_nil()
        && request.activation_id.is_nil()
        && request.epoch == 0;
    !cut.dataset_id.is_nil()
        && !cut.activation_id.is_nil()
        && cut.epoch > 0
        && (discover
            || (request.dataset_id == cut.dataset_id
                && request.activation_id == cut.activation_id
                && request.epoch == cut.epoch))
}

fn header_reason(
    kind: &str,
    reason: Option<&str>,
    count: usize,
) -> Result<Option<UnavailableReason>, HourlyError> {
    match (kind, reason, count) {
        ("unavailable", Some(reason), 1) => Ok(Some(UnavailableReason::parse(reason))),
        ("header", None, 1..) => Ok(None),
        _ => Err(HourlyError::UnexpectedShape),
    }
}

/// The typed evidence of one `quota_usage_hourly` result: a header and its
/// rows, or one `unavailable` row. Shared by every login that calls it (the
/// ledger task here, `failover` in restore step 9).
pub fn hourly_evidence_from_rows(
    request: HourlyEvidenceRequest,
    rows: &[PgRow],
) -> Result<HourlyEvidence, HourlyError> {
    let (header, data) = rows.split_first().ok_or(HourlyError::UnexpectedShape)?;
    let scope = Scope::read(header)?;
    scope.check(&request)?;
    if header
        .try_get::<Option<Uuid>, _>("organization_id")?
        .is_some()
        || header
            .try_get::<Option<DateTime<Utc>>, _>("hour_utc")?
            .is_some()
    {
        return Err(HourlyError::UnexpectedShape);
    }
    if let Some(reason) = header_reason(
        header.try_get("evidence_kind")?,
        header.try_get("unavailable_reason")?,
        rows.len(),
    )? {
        return Ok(HourlyEvidence::Unavailable(UnavailableEvidence {
            request,
            reason,
        }));
    }
    let source_cut = read_cut(header)?;
    if !same_origin(&request, &source_cut) {
        return Ok(HourlyEvidence::Unavailable(UnavailableEvidence {
            request,
            reason: UnavailableReason::UnknownOrigin,
        }));
    }
    let source_snapshot_id: String = header.try_get("source_snapshot_id")?;
    if source_snapshot_id.is_empty() || source_cut.txid.is_some() != source_cut.seq.is_some() {
        return Err(HourlyError::UnexpectedShape);
    }
    let mut data_rows = Vec::with_capacity(data.len());
    for row in data {
        Scope::read(row)?.check(&request)?;
        if row.try_get::<&str, _>("evidence_kind")? != "row"
            || row
                .try_get::<Option<&str>, _>("unavailable_reason")?
                .is_some()
            || read_cut(row)? != source_cut
            || row.try_get::<&str, _>("source_snapshot_id")? != source_snapshot_id
        {
            return Err(HourlyError::UnexpectedShape);
        }
        let organization_id = row.try_get("organization_id")?;
        let hour_utc = row.try_get("hour_utc")?;
        if !scope.contains(organization_id, hour_utc) {
            return Err(HourlyError::UnexpectedShape);
        }
        data_rows.push(HourlyRow {
            organization_id,
            project_id: row.try_get("project_id")?,
            env_kind: row.try_get("env_kind")?,
            source_class: row.try_get("source_class")?,
            hour_utc,
            billable: row.try_get("billable")?,
            diagnostic: row.try_get("diagnostic")?,
        });
    }
    Ok(HourlyEvidence::Covered(CoveredEvidence {
        request,
        source_cut,
        source_snapshot_id,
        rows: data_rows,
    }))
}

#[cfg(test)]
#[path = "hourly_tests.rs"]
mod tests;

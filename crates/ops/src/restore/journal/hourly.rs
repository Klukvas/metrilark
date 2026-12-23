//! `journal.quota_usage_hourly` under the `failover` login (4-07 S4 EXECUTE,
//! restore step 9): the source of `ledger_restore_gap`. The rows are typed
//! by the metering consumer; this module owns only the literal.

use metrilark_metering::{
    HourlyError, HourlyEvidence, HourlyEvidenceRequest, OrganizationScope,
    hourly_evidence_from_rows,
};
use sqlx::PgConnection;

/// The journal's hourly evidence for the request; `Unavailable` is a value,
/// an invalid interval is [`HourlyError::InvalidInterval`].
pub async fn quota_usage_hourly(
    connection: &mut PgConnection,
    request: HourlyEvidenceRequest,
) -> Result<HourlyEvidence, HourlyError> {
    let organization = match request.organization_scope {
        OrganizationScope::All => None,
        OrganizationScope::One(id) => Some(id),
    };
    // One-line sqlx::query("…") without a trailing comma: cp_source_checks.
    #[rustfmt::skip]
    let rows = sqlx::query("SELECT evidence_kind, unavailable_reason, organization_scope_kind, organization_scope_id, source_dataset_id, source_activation_id, source_epoch, cut_txid::text, cut_seq, source_snapshot_id, scope_from, scope_to, organization_id, project_id, env_kind, source_class, hour_utc, billable, diagnostic FROM journal.quota_usage_hourly($1, $2, $3)")
        .bind(request.from_hour)
        .bind(request.to_hour)
        .bind(organization)
        .fetch_all(&mut *connection)
        .await;
    match rows {
        Ok(rows) => hourly_evidence_from_rows(request, &rows),
        Err(error) if is_invalid_interval(&error) => Err(HourlyError::InvalidInterval),
        Err(error) => Err(error.into()),
    }
}

fn is_invalid_interval(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|database| database.code())
        .as_deref()
        == Some("22P02")
}

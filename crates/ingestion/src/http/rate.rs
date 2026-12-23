//! HTTP ordering around local admission. No body is polled here.
use super::{
    ControlPlane, HttpError, HttpState, KeyChannel, RefusalCode, Resolved, UnavailableReason, auth,
    body, lookup, project,
};
use crate::admission::{EventRefusal, FailedLookupRefusal, LookupKind, Refusal, count_refusal};
use axum::extract::Request;
use std::net::IpAddr;

pub(super) async fn before_body<W, C: ControlPlane>(
    state: &HttpState<W, C>,
    prepared: Result<auth::Authorization, HttpError>,
    ip: Option<IpAddr>,
) -> Result<(auth::Authorization, Resolved), HttpError> {
    // Preserve the established auth/media error priority, but charge every
    // failed request: a bearer header alone proves no backend authorization.
    let is_backend = prepared
        .as_ref()
        .is_ok_and(|auth| auth.credential.channel == KeyChannel::Backend);
    if !is_backend {
        let debit = debit_request(state, ip);
        // Step 0 and the normative auth/media matrix outrank 0a, but
        // erroneous requests still spend their prefix request budget.
        if prepared.is_ok() {
            debit?;
        }
    }
    let authorization = prepared?;
    let result = lookup(state, &authorization.credential, false, ip).await;
    if is_backend && result.is_err() {
        debit_request(state, ip)?;
    }
    Ok((authorization, project(result?)?))
}
pub(super) fn prepare(request: &Request) -> Result<auth::Authorization, HttpError> {
    let credentials = auth::extract(request.headers(), request.uri())?;
    body::content_type(request.headers(), credentials.query_public)?;
    credentials.authorize()
}
fn debit_request<W, C: ControlPlane>(
    state: &HttpState<W, C>,
    ip: Option<IpAddr>,
) -> Result<(), HttpError> {
    let snapshot = state.control.admission_snapshot().ok().flatten();
    state
        .rates
        .request(ip, snapshot.as_ref())
        .map_err(rate_error)
}
pub(super) fn events<W, C: ControlPlane>(
    state: &HttpState<W, C>,
    resolved: &Resolved,
    ip: Option<IpAddr>,
    count: usize,
    diagnostic: bool,
    commit: bool,
    snapshot: crate::admission::Snapshot,
) -> Result<bool, HttpError> {
    let snapshot = snapshot.map_err(HttpError::unavailable)?;
    state
        .rates
        .events_current(resolved, ip, count, diagnostic, snapshot.as_ref(), commit)
        .map_err(|error| match error {
            EventRefusal::Rate(refusal) => rate_error(refusal),
            EventRefusal::Global => HttpError::unavailable(UnavailableReason::GlobalCeiling),
            EventRefusal::Snapshot => {
                HttpError::unavailable(UnavailableReason::BudgetSnapshotStale)
            }
        })
}
fn rate_error(refusal: Refusal) -> HttpError {
    HttpError::refused(RefusalCode::RateLimited, refusal.retry_after).scoped(refusal.scope)
}
/// A search refused by its failure budget before it was sent: the prefix
/// answers 429 `ip_prefix`, the shared service bucket 503 (ADR-0004 п. 5).
pub(super) fn failed_lookup_refused(kind: LookupKind, refusal: FailedLookupRefusal) -> HttpError {
    count_refusal(kind, refusal);
    match refusal {
        FailedLookupRefusal::Prefix(refusal) => {
            HttpError::lookup_rate_limited(refusal.retry_after).scoped(refusal.scope)
        }
        FailedLookupRefusal::Service => HttpError::unavailable(match kind {
            LookupKind::DiagnosticToken => UnavailableReason::FailedLookupLimit,
            LookupKind::PublicId => UnavailableReason::PublicIdLookupLimit,
            // Same reason as a token: both are already in the SLO rules.
            LookupKind::BackendKey => UnavailableReason::FailedLookupLimit,
        }),
    }
}

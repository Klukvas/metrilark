//! Live diagnostic-token path for ticket 3-06.
use super::{
    ControlPlane, DiagnosticLookup, DiagnosticOutcome, DiagnosticReserve, DiagnosticTokenStatus,
    HttpError, HttpState, Resolved,
};
use crate::{
    admission::{LookupKind, TokenHash},
    journal::UnavailableReason,
};
use axum::extract::Request;
use sha2::{Digest, Sha256};
use std::{net::IpAddr, time::Duration};
use uuid::Uuid;

/// Format/CRC + primary lookup. A successful bind returns the token id.
pub(super) async fn bind<W, C: ControlPlane>(
    state: &HttpState<W, C>,
    token: Result<Option<String>, HttpError>,
    resolved: &Resolved,
    ip: Option<IpAddr>,
) -> Result<Uuid, HttpError> {
    match check(state, token, resolved, ip).await? {
        TokenOutcome::Lookup(DiagnosticLookup::Found {
            token_id,
            status: DiagnosticTokenStatus::Ok,
        }) => Ok(token_id),
        TokenOutcome::Lookup(DiagnosticLookup::Found { token_id, status }) => {
            state.control.diagnostic_token_outcome(
                token_id,
                resolved.tenant.project_id,
                status_outcome(status),
            );
            Err(HttpError::new(400, "diagnostic_token_invalid"))
        }
        TokenOutcome::Lookup(DiagnosticLookup::Unknown)
        | TokenOutcome::Lookup(DiagnosticLookup::NotImplemented)
        | TokenOutcome::InvalidToken => Err(HttpError::new(400, "diagnostic_token_invalid")),
        TokenOutcome::Lookup(DiagnosticLookup::Unavailable) => {
            Err(HttpError::unavailable(UnavailableReason::DiagnosticLookup))
        }
    }
}

pub(super) async fn check<W, C: ControlPlane>(
    state: &HttpState<W, C>,
    token: Result<Option<String>, HttpError>,
    resolved: &Resolved,
    ip: Option<IpAddr>,
) -> Result<TokenOutcome, HttpError> {
    let token = token?;
    let snapshot = state.control.admission_snapshot().ok().flatten();
    let permit = state
        .rates
        .reserve_diagnostic(ip, snapshot.as_ref())
        .map_err(|refusal| {
            super::rate::failed_lookup_refused(LookupKind::DiagnosticToken, refusal)
        })?;
    let token = token.and_then(|raw| crate::ids::normalize_public(&raw, "dt").ok());
    let outcome = match token {
        None => Ok(TokenOutcome::InvalidToken),
        // A token of another environment still goes to the one primary search:
        // only it returns the token_id that reserve/outcome need, and
        // binding_mismatch spends the failure budget like an unknown hash.
        Some(token) => {
            let key = TokenHash {
                digest: Sha256::digest(token.as_bytes()).into(),
                project: resolved.tenant.project_id,
                environment: resolved.tenant.environment_id,
                source: resolved.tenant.source_class.as_str(),
            };
            unknown(state, key, resolved).await
        }
    };
    // Format/CRC errors and negative-cache hits spend the same budget as
    // primary misses; caching must not provide a failure-budget bypass. Only
    // a finished search can release it: a cancelled one stays a failure.
    if outcome.as_ref().is_ok_and(|outcome| {
        matches!(
            outcome,
            TokenOutcome::InvalidToken
                | TokenOutcome::Lookup(DiagnosticLookup::Unknown)
                | TokenOutcome::Lookup(DiagnosticLookup::Found {
                    status: DiagnosticTokenStatus::BindingMismatch(_),
                    ..
                })
        )
    }) {
        permit.failed();
    } else {
        permit.released();
    }
    outcome
}

/// Retain the single primary result for reserve/outcome, including the ID of
/// an unusable token owned by this project.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum TokenOutcome {
    Lookup(DiagnosticLookup),
    InvalidToken,
}

async fn unknown<W, C: ControlPlane>(
    state: &HttpState<W, C>,
    key: TokenHash,
    resolved: &Resolved,
) -> Result<TokenOutcome, HttpError> {
    if state.rates.token_unknown(key) {
        return Ok(TokenOutcome::Lookup(DiagnosticLookup::Unknown));
    }
    // Cache only trusted unknown results, bound to project/environment/source:
    // a foreign-project miss must never poison the legitimate owner's token.
    match tokio::time::timeout(
        Duration::from_millis(500),
        state
            .control
            .diagnostic_token_lookup(key.digest, &resolved.tenant),
    )
    .await
    {
        Ok(DiagnosticLookup::Unknown) => {
            state.rates.remember_unknown_token(key);
            Ok(TokenOutcome::Lookup(DiagnosticLookup::Unknown))
        }
        Ok(result @ (DiagnosticLookup::Found { .. } | DiagnosticLookup::NotImplemented)) => {
            Ok(TokenOutcome::Lookup(result))
        }
        Ok(DiagnosticLookup::Unavailable) | Err(_) => {
            Err(HttpError::unavailable(UnavailableReason::DiagnosticLookup))
        }
    }
}

pub(super) fn token(
    request: &Request,
    channel: super::KeyChannel,
) -> Result<Option<String>, HttpError> {
    let query = url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
        .find_map(|(key, value)| (key == "dt").then(|| value.into_owned()));
    let headers = request.headers().get_all("x-metrilark-diagnostic");
    let mut values = headers.iter();
    let header = values.next();
    if values.next().is_some()
        || (header.is_some() && query.is_some())
        || (query.is_some() && channel != super::KeyChannel::Public)
        || (header.is_some() && channel != super::KeyChannel::Backend)
    {
        return Err(HttpError::new(400, "diagnostic_token_invalid"));
    }
    Ok(query.or_else(|| {
        header
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    }))
}

/// First 8 bytes of SHA-256(`event_id`) — `diagnostic_token.used_event_tags`.
pub(super) fn event_tag(event_id: &str) -> [u8; 8] {
    let digest = Sha256::digest(event_id.as_bytes());
    let mut tag = [0_u8; 8];
    tag.copy_from_slice(&digest[..8]);
    tag
}

pub(super) async fn reserve<W, C: ControlPlane>(
    state: &HttpState<W, C>,
    token_id: Uuid,
    resolved: &Resolved,
    event_id: &str,
) -> Result<(), HttpError> {
    match tokio::time::timeout(
        Duration::from_millis(500),
        state
            .control
            .diagnostic_token_reserve(token_id, &resolved.tenant, event_tag(event_id)),
    )
    .await
    {
        Ok(DiagnosticReserve::Ok) => Ok(()),
        Ok(status) => {
            if let Some(outcome) = reserve_outcome(status) {
                report_outcome(state, token_id, resolved.tenant.project_id, outcome);
            }
            match status {
                DiagnosticReserve::Unavailable => {
                    Err(HttpError::unavailable(UnavailableReason::DiagnosticReserve))
                }
                _ => Err(HttpError::new(400, "diagnostic_token_invalid")),
            }
        }
        Err(_) => Err(HttpError::unavailable(UnavailableReason::DiagnosticReserve)),
    }
}

fn reserve_outcome(status: DiagnosticReserve) -> Option<DiagnosticOutcome> {
    match status {
        DiagnosticReserve::Ok | DiagnosticReserve::Unavailable | DiagnosticReserve::Unknown => None,
        DiagnosticReserve::Expired => Some(DiagnosticOutcome::Expired),
        DiagnosticReserve::Replaced => Some(DiagnosticOutcome::Replaced),
        DiagnosticReserve::Exhausted => Some(DiagnosticOutcome::Exhausted),
        DiagnosticReserve::BindingMismatch => Some(DiagnosticOutcome::Mismatch),
    }
}

pub(super) fn report_outcome<W, C: ControlPlane>(
    state: &HttpState<W, C>,
    token_id: Uuid,
    project_id: Uuid,
    outcome: DiagnosticOutcome,
) {
    state
        .control
        .diagnostic_token_outcome(token_id, project_id, outcome);
}

fn status_outcome(status: DiagnosticTokenStatus) -> DiagnosticOutcome {
    match status {
        DiagnosticTokenStatus::Ok => DiagnosticOutcome::Accepted,
        DiagnosticTokenStatus::Expired => DiagnosticOutcome::Expired,
        DiagnosticTokenStatus::Replaced => DiagnosticOutcome::Replaced,
        DiagnosticTokenStatus::Exhausted => DiagnosticOutcome::Exhausted,
        DiagnosticTokenStatus::BindingMismatch(_) => DiagnosticOutcome::Mismatch,
    }
}

pub(super) fn answer_outcome(
    answer: &Result<super::outcome::Answered, super::outcome::Refused>,
) -> DiagnosticOutcome {
    match answer {
        Ok(answered) if answered.tally.events(super::outcome::Outcome::Accepted) > 0 => {
            DiagnosticOutcome::Accepted
        }
        Ok(_) => DiagnosticOutcome::InvalidPayload,
        Err(refused) => match refused.error.code() {
            "quota_exceeded" => DiagnosticOutcome::QuotaExceeded,
            "rate_limited" => DiagnosticOutcome::RateLimited,
            "temporarily_unavailable" => DiagnosticOutcome::TemporarilyUnavailable,
            "hostname_not_allowed" => DiagnosticOutcome::HostnameNotAllowed,
            "event_name_blocked" => DiagnosticOutcome::EventNameBlocked,
            "payload_too_large" => DiagnosticOutcome::PayloadTooLarge,
            "invalid_occurred_at" => DiagnosticOutcome::InvalidOccurredAt,
            "event_too_old" => DiagnosticOutcome::EventTooOld,
            _ => DiagnosticOutcome::InvalidPayload,
        },
    }
}

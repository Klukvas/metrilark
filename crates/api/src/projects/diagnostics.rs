use super::Scoped;
use crate::{dto, error::ApiError, http::App};
use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use metrilark_query::{
    ActiveCheck, DiagnosticsState, LastCheck, QUIET_LIMIT, assemble_diagnostics,
    filter_privacy_keys, map_token_outcome, now as report_now,
};
use metrilark_storage::projects::{DiagnosticTokenInput, DiagnosticsCpSnapshot};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Instant;

pub(super) async fn create(request: &Scoped<'_>, body: &[u8]) -> Result<Response, ApiError> {
    let Scoped {
        repository,
        session,
        rule,
        org,
        project,
    } = request;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        environment: String,
        source_class: String,
    }
    let input: Input = dto::parse(body)?;
    let created = repository
        .create_diagnostic_token(
            &session.digest,
            rule,
            *org,
            *project,
            &DiagnosticTokenInput {
                environment: input.environment,
                source_class: input.source_class,
            },
        )
        .await?;
    Ok(created_response(json!({
        "token": created.token,
        "environment": created.view.environment,
        "source_class": created.view.source_class,
        "expires_at": created.view.expires_at,
        "max_events": created.view.max_events,
    })))
}

pub(super) async fn get(
    app: &App,
    request: &Scoped<'_>,
    query: &str,
) -> Result<Response, ApiError> {
    let environment = parse_environment(query)?;
    let Scoped {
        repository,
        session,
        rule,
        org,
        project,
    } = request;
    let started = Instant::now();
    let cp = repository
        .diagnostics_cp(&session.digest, rule, *org, *project, environment)
        .await?;
    let hidden = repository
        .hidden_property_keys(&session.digest, rule, *org, *project)
        .await?;
    let now = report_now().max(cp.server_now);
    let generation = u64::try_from(cp.generation).unwrap_or(1);
    let since = now - QUIET_LIMIT;
    let (from, to) = analytic_window(since, now);

    let (ch_ok, ch) = match app.query_ch.as_ref() {
        Some(client) => {
            match metrilark_storage::diagnostics_ch::load_diagnostics_counters(
                client,
                metrilark_storage::diagnostics_ch::DiagnosticsChScope {
                    project: *project,
                    environment: cp.environment_id,
                    generation,
                    from,
                    to,
                    since,
                    stream: &app.checkpoint_stream,
                },
            )
            .await
            {
                Ok(counters) => (true, counters),
                Err(_) => (false, Default::default()),
            }
        }
        None => (false, Default::default()),
    };

    let read_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    // Unreadable CH (or missing client) counts as a failed storage read for status.
    let storage_read_ms = if ch_ok {
        read_ms
    } else {
        read_ms.max(metrilark_query::READ_LIMIT_MS + 1)
    };

    let state = build_state(&cp, &ch, &hidden, now, storage_read_ms);
    let sdk: Vec<_> = cp
        .sdk_seen
        .iter()
        .map(|r| metrilark_query::SdkSeenRow {
            source_class: r.source_class.clone(),
            sdk_name: r.sdk_name.clone(),
            major: r.major,
            minor: r.minor,
            patch: r.patch,
            hours_seen: r.hours_seen,
            last_seen_at: r.last_seen_at,
            support_ends_at: r.support_ends_at,
        })
        .collect();
    let body = assemble_diagnostics(environment, &state, &sdk, now);
    Ok(Json(body).into_response())
}

pub(super) fn parse_environment(query: &str) -> Result<&str, ApiError> {
    let mut environment = None;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if key == "environment" {
            environment = Some(value.into_owned());
        }
    }
    match environment.as_deref() {
        Some("production" | "staging") => {
            // Re-borrow from query is awkward after into_owned; validate then return static.
            if environment.as_deref() == Some("production") {
                Ok("production")
            } else {
                Ok("staging")
            }
        }
        Some(_) => Err(ApiError::field("query.environment", "invalid_format")),
        None => Err(ApiError::field("query.environment", "required")),
    }
}

fn analytic_window(since: DateTime<Utc>, now: DateTime<Utc>) -> (NaiveDate, NaiveDate) {
    let from = since.date_naive();
    let to = now.date_naive();
    (from, to)
}

fn build_state(
    cp: &DiagnosticsCpSnapshot,
    ch: &metrilark_storage::diagnostics_ch::DiagnosticsChCounters,
    hidden: &[String],
    now: DateTime<Utc>,
    storage_read_ms: u64,
) -> DiagnosticsState {
    let last_accepted_at = cp.last_rows.iter().filter_map(|r| r.last_accepted_at).max();
    let hour_ago = now - Duration::hours(1);
    let day_ago = now - QUIET_LIMIT;

    let mut accepted_24h = 0u64;
    let mut accepted_1h = 0u64;
    let mut rejected_1h = 0u64;
    let mut rejected_by_code: BTreeMap<String, u64> = BTreeMap::new();
    let mut rejected_by_code_1h: BTreeMap<String, u64> = BTreeMap::new();
    for row in &cp.hourly {
        let events = u64::try_from(row.events).unwrap_or(0);
        if row.outcome == "accepted" {
            if row.hour_utc > day_ago {
                accepted_24h = accepted_24h.saturating_add(events);
            }
            if row.hour_utc > hour_ago {
                accepted_1h = accepted_1h.saturating_add(events);
            }
        } else {
            if row.hour_utc > day_ago {
                *rejected_by_code.entry(row.outcome.clone()).or_default() += events;
            }
            if row.hour_utc > hour_ago {
                rejected_1h = rejected_1h.saturating_add(events);
                *rejected_by_code_1h.entry(row.outcome.clone()).or_default() += events;
            }
        }
    }

    let last_check = cp.tokens.iter().max_by_key(|t| t.created_at).map(|t| {
        let (outcome, reason_code) =
            map_token_outcome(t.last_outcome.as_deref(), t.expires_at, now);
        LastCheck {
            source_class: t.source_class.clone(),
            issued_at: t.created_at,
            expires_at: t.expires_at,
            outcome,
            reason_code,
        }
    });

    let accepted_after_last_check = match (&last_check, last_accepted_at) {
        (Some(check), Some(last)) => last > check.issued_at,
        _ => false,
    };

    let mut active_checks: Vec<ActiveCheck> = cp
        .tokens
        .iter()
        .filter(|t| t.replaced_at.is_none() && t.expires_at > now)
        .map(|t| ActiveCheck {
            source_class: t.source_class.clone(),
            expires_at: t.expires_at,
        })
        .collect();
    active_checks.sort_by(|a, b| a.source_class.cmp(&b.source_class));

    let mut privacy = ch.privacy_redactions.clone();
    for (k, v) in &ch.removed_key_names {
        // Surface deleted-key names in privacy_redactions until OpenAPI grows a field.
        *privacy.entry(k.clone()).or_default() += *v;
    }
    let privacy_redactions = filter_privacy_keys(&privacy, hidden);

    DiagnosticsState {
        storage_read_ms,
        ingest_outcome_flushed_at: cp.ingest_outcome_flushed_at,
        last_check,
        accepted_after_last_check,
        accepted_24h,
        accepted_1h,
        rejected_1h,
        ever_accepted: last_accepted_at.is_some(),
        last_accepted_at,
        processed_until: ch.processed_until,
        active_checks,
        rejected_by_code,
        rejected_by_code_1h,
        bots: ch.bots,
        events_without_visitor: ch.events_without_visitor,
        quarantined: ch.quarantined,
        privacy_redactions,
    }
}

fn created_response(body: serde_json::Value) -> Response {
    let mut response = (StatusCode::CREATED, Json(body)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_diagnostic_token_sets_cache_control_no_store() {
        let response = created_response(json!({
            "token": "mlk_prod_dt_fixture",
            "environment": "production",
            "source_class": "public_browser",
            "expires_at": "2026-12-08T00:00:00Z",
            "max_events": 10,
        }));
        assert_eq!(response.status(), StatusCode::CREATED);
        assert_eq!(
            response
                .headers()
                .get(header::CACHE_CONTROL)
                .map(|v| v.as_bytes()),
            Some(b"no-store".as_slice())
        );
    }

    /// The token row and hourly outcome behind the DTO case
    /// `diag-rejected-token-expired`: the event came after the token's
    /// expiry, ingestion wrote `last_outcome = diagnostic_token_expired`.
    #[test]
    fn expired_token_refusal_is_rejected_with_its_reason() {
        use metrilark_storage::diagnostics_ch::DiagnosticsChCounters;
        use metrilark_storage::projects::{DiagnosticTokenRow, OutcomeHourRow};

        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../docs/contracts/fixtures/dto/diagnostics.json"
        ))
        .expect("diagnostics fixture");
        let case = fixture["cases"]
            .as_array()
            .expect("cases")
            .iter()
            .find(|case| case["id"] == "diag-rejected-token-expired")
            .expect("diag-rejected-token-expired");
        let at = |value: &str| {
            DateTime::parse_from_rfc3339(value)
                .expect("instant")
                .with_timezone(&Utc)
        };
        let now = at(case["request"]["now"].as_str().expect("now"));
        let check = &case["context"]["state"]["last_check"];
        let cp = DiagnosticsCpSnapshot {
            environment: "production".into(),
            environment_id: uuid::Uuid::nil(),
            generation: 1,
            ingest_outcome_flushed_at: Some(at("2026-11-11T09:59:46Z")),
            tokens: vec![DiagnosticTokenRow {
                source_class: "public_browser".into(),
                created_at: at(check["issued_at"].as_str().expect("issued_at")),
                expires_at: at(check["expires_at"].as_str().expect("expires_at")),
                replaced_at: None,
                last_outcome: Some("diagnostic_token_expired".into()),
                last_attempt_at: Some(at("2026-11-11T09:47:00Z")),
            }],
            hourly: vec![OutcomeHourRow {
                hour_utc: at("2026-11-11T09:00:00Z"),
                outcome: "diagnostic_token_invalid".into(),
                events: 1,
            }],
            last_rows: vec![],
            sdk_seen: vec![],
            server_now: now,
        };
        let ch = DiagnosticsChCounters::default();
        let state = build_state(&cp, &ch, &[], now, 35);
        let body = assemble_diagnostics("production", &state, &[], now);
        assert_eq!(body, case["response"]);
    }

    #[test]
    fn parse_environment_requires_closed_values() {
        assert_eq!(
            parse_environment("environment=production").unwrap(),
            "production"
        );
        assert_eq!(parse_environment("environment=staging").unwrap(), "staging");
        assert!(parse_environment("").is_err());
        assert!(parse_environment("environment=dev").is_err());
    }
}

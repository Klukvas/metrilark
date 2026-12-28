use crate::{
    Rejection, SourceClass,
    journal::{EventOutcome, EventResult, RefusalCode, UnavailableReason, WriteError},
    retry::{RetryClass, RetryJitter, SystemJitter},
};
use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

/// Closed scope vocabulary of the ingestion HTTP contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    IpPrefix,
    Organization,
    Environment,
    Project,
}

/// 503 retry delays are classes resolved with the server's jitter at render
/// time; fixed values (429 quota/rate) are never jittered.
#[derive(Clone, Copy, Debug)]
enum Retry {
    Seconds(u16),
    Class(RetryClass),
}
#[derive(Debug)]
pub(super) struct HttpError {
    rejection: Rejection,
    retry_after: Option<Retry>,
    /// Cause of a 503: only the closed metric label, never part of the client response.
    reason: Option<UnavailableReason>,
    scope: Option<Scope>,
}
impl HttpError {
    pub fn new(status: u16, code: &'static str) -> Self {
        Self {
            rejection: Rejection::new(status, code),
            retry_after: None,
            reason: None,
            scope: None,
        }
    }
    pub fn unauthorized() -> Self {
        Self::new(401, "unauthorized")
    }
    pub fn unavailable(reason: UnavailableReason) -> Self {
        Self {
            retry_after: Some(Retry::Class(reason.class())),
            reason: Some(reason),
            ..Self::new(503, "temporarily_unavailable")
        }
    }
    /// The closed response code, for the outcome tally.
    pub fn code(&self) -> &'static str {
        self.rejection.code
    }
    #[cfg(test)]
    pub fn unavailable_reason(&self) -> Option<UnavailableReason> {
        self.reason
    }
    pub fn refused(code: RefusalCode, retry: u16) -> Self {
        match code {
            RefusalCode::ProjectUnavailable => Self::new(410, "project_unavailable"),
            RefusalCode::QuotaExceeded => Self {
                retry_after: Some(Retry::Seconds(300)),
                ..Self::new(429, "quota_exceeded")
            },
            RefusalCode::RateLimited => Self {
                retry_after: Some(Retry::Seconds(retry.clamp(1, 60))),
                ..Self::new(429, "rate_limited")
            },
        }
    }
    /// Prefix failure budget of a search: hour-rate refills, up to 180 s.
    pub fn lookup_rate_limited(retry: u16) -> Self {
        Self {
            retry_after: Some(Retry::Seconds(retry.clamp(1, 180))),
            ..Self::new(429, "rate_limited")
        }
    }
    pub fn scoped(mut self, scope: Scope) -> Self {
        if self.rejection.http_status == 429 && self.scope.is_none() {
            self.scope = Some(scope);
        }
        self
    }
}
impl From<Rejection> for HttpError {
    fn from(rejection: Rejection) -> Self {
        Self {
            rejection,
            retry_after: None,
            reason: None,
            scope: None,
        }
    }
}
impl From<WriteError> for HttpError {
    fn from(error: WriteError) -> Self {
        match error {
            WriteError::Refused { code, retry_after } => Self::refused(code, retry_after),
            WriteError::Unavailable { reason, .. } => Self::unavailable(reason),
        }
    }
}
impl IntoResponse for HttpError {
    fn into_response(self) -> Response {
        self.render(&SystemJitter)
    }
}
impl HttpError {
    pub fn render(self, jitter: &dyn RetryJitter) -> Response {
        let mut error =
            json!({"code": self.rejection.code, "message": message(self.rejection.code)});
        if let Some(details) = self.rejection.details {
            error["details"] = json!(details);
        }
        if let Some(scope) = self.scope {
            error["scope"] = json!(scope);
        }
        let reason = self.reason.map_or_else(
            || ResponseReason::contract(self.rejection.code),
            ResponseReason::unavailable,
        );
        let mut response = respond(self.rejection.http_status, reason, error);
        let seconds = self.retry_after.map(|retry| match retry {
            Retry::Seconds(seconds) => seconds,
            Retry::Class(class) => class.retry_after(jitter),
        });
        if let Some(value) =
            seconds.and_then(|value| HeaderValue::from_str(&value.to_string()).ok())
        {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        response
    }
}

pub(super) fn event_value(event: &EventResult, source: SourceClass) -> Value {
    let mut value = json!({"index": event.index});
    if let Some(id) = &event.event_id {
        value["event_id"] = json!(id);
    }
    let trusted = source == SourceClass::TrustedServer;
    match &event.outcome {
        EventOutcome::Accepted { accepted_at, .. } => {
            value["status"] = json!("accepted");
            if trusted {
                value["accepted_at"] = timestamp(*accepted_at);
            }
        }
        EventOutcome::Duplicate {
            accepted_at,
            original_event_id,
            business_key_duplicate,
        } => {
            value["status"] = json!("duplicate");
            if trusted {
                value["accepted_at"] = timestamp(*accepted_at);
                if *business_key_duplicate {
                    value["code"] = json!("business_key_duplicate");
                    if let Some(id) = original_event_id {
                        value["original_event_id"] = json!(id);
                    }
                }
            }
        }
        // Best effort by contract: the client must neither retry nor report it.
        EventOutcome::Shed => value["status"] = json!("accepted"),
        EventOutcome::Conflict => {
            value["status"] = json!("conflict");
            value["code"] = json!("event_conflict");
        }
        EventOutcome::Rejected(rejection) => {
            value["status"] = json!("rejected");
            value["code"] = json!(rejection.code);
            if let Some(details) = &rejection.details {
                value["details"] = json!(details);
            }
        }
    }
    value
}
fn timestamp(instant: chrono::DateTime<chrono::Utc>) -> Value {
    json!(instant.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true))
}
pub(super) fn events(
    events: Vec<EventResult>,
    batch_id: Option<String>,
    batch: bool,
    source: SourceClass,
) -> Response {
    let status = event_status(&events, batch);
    count_events(&events, source);
    if !batch && status != 202 {
        return single_error(events);
    }
    let results: Vec<_> = events
        .iter()
        .map(|event| event_value(event, source))
        .collect();
    let mut value = json!({"results":results});
    if let Some(id) = batch_id {
        value["batch_id"] = json!(id);
    }
    respond(status, ResponseReason::OK, value)
}
fn event_status(events: &[EventResult], batch: bool) -> u16 {
    if batch {
        return 202;
    }
    events.first().map_or(400, |event| match &event.outcome {
        EventOutcome::Accepted { .. } | EventOutcome::Duplicate { .. } | EventOutcome::Shed => 202,
        EventOutcome::Conflict => 409,
        EventOutcome::Rejected(rejection) => rejection.http_status,
    })
}
/// Per-event counters of ADR-0002 §13. Prometheus labels must not carry a
/// project or an organization (ADR-0001 §11), so the counters are service-wide
/// with closed labels only; per-project figures belong to the journal.
fn count_events(events: &[EventResult], source: SourceClass) {
    let source_class = source.as_str();
    for event in events {
        metrics::counter!("ingest_events_total", "result" => event_result(&event.outcome))
            .increment(1);
        if let EventOutcome::Rejected(rejection) = &event.outcome {
            metrics::counter!("ingest_event_rejections_total", "code" => rejection_code(rejection.code), "source_class" => source_class).increment(1);
        }
        for flag in event_flags(event) {
            metrics::counter!("ingest_event_flags_total", "flag" => flag, "source_class" => source_class).increment(1);
        }
    }
}
fn event_result(outcome: &EventOutcome) -> &'static str {
    match outcome {
        EventOutcome::Accepted { .. } => "accepted",
        EventOutcome::Duplicate { .. } => "duplicate",
        EventOutcome::Conflict => "conflict",
        EventOutcome::Shed => "shed",
        EventOutcome::Rejected(_) => "rejected",
    }
}
/// Event rejection codes of the contract; an unlisted code folds into `other`.
const EVENT_REJECTION_CODES: [&str; 6] = [
    "invalid_payload",
    "payload_too_large",
    "invalid_occurred_at",
    "event_too_old",
    "hostname_not_allowed",
    "event_name_blocked",
];
fn rejection_code(code: &str) -> &'static str {
    EVENT_REJECTION_CODES
        .into_iter()
        .find(|known| *known == code)
        .unwrap_or(OTHER)
}
fn event_flags(event: &EventResult) -> Vec<&'static str> {
    match &event.outcome {
        EventOutcome::Accepted {
            accepted_at,
            late,
            clock_skew,
        } => {
            let replay = event
                .event_id
                .as_deref()
                .is_some_and(|id| replay_suspected(id, *accepted_at));
            [
                (*clock_skew, "clock_skew"),
                (*late, "late"),
                (replay, "replay_suspected"),
            ]
            .into_iter()
            .filter_map(|(raised, flag)| raised.then_some(flag))
            .collect()
        }
        EventOutcome::Duplicate {
            business_key_duplicate: true,
            ..
        } => vec!["business_key_duplicate"],
        _ => Vec::new(),
    }
}
/// Dedup window W = 96 h (ADR-0002 §7), in milliseconds.
const DEDUP_WINDOW_MS: i64 = 96 * 60 * 60 * 1000;
/// «Подозрение на повтор вне окна» (ADR-0002 §12, §13): a new event whose
/// `event_id` is a UUIDv7 minted more than W before `accepted_at`. The embedded
/// time is never trusted for anything else, so a future or a non-UUIDv7 id is
/// simply not suspected.
pub(super) fn replay_suspected(event_id: &str, accepted_at: DateTime<Utc>) -> bool {
    uuid7_millis(event_id)
        .is_some_and(|minted| minted < accepted_at.timestamp_millis() - DEDUP_WINDOW_MS)
}
/// Unix milliseconds of a hyphenated RFC 9562 UUIDv7 (its first 48 bits).
fn uuid7_millis(event_id: &str) -> Option<i64> {
    // `try_parse` also takes the simple, braced and URN forms; the SDK sends 36.
    if event_id.len() != 36 {
        return None;
    }
    let id = uuid::Uuid::try_parse(event_id).ok()?;
    if id.get_version_num() != 7 || id.get_variant() != uuid::Variant::RFC4122 {
        return None;
    }
    Some(
        id.as_bytes()[..6]
            .iter()
            .fold(0_i64, |millis, byte| millis << 8 | i64::from(*byte)),
    )
}
fn single_error(events: Vec<EventResult>) -> Response {
    match events.into_iter().next().map(|event| event.outcome) {
        Some(EventOutcome::Conflict) => HttpError::new(409, "event_conflict").into_response(),
        Some(EventOutcome::Rejected(rejection)) => HttpError::from(rejection).into_response(),
        _ => HttpError::new(400, "invalid_payload").into_response(),
    }
}
/// Closed `reason` label of `ingest_responses_total` (ADR-0001 §11 «Метрика
/// ответов приёма»): `ok`, a contract error code, or the cause of a 503. The
/// field is private, so `respond` cannot receive free text, a project or an
/// organization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ResponseReason(&'static str);
impl ResponseReason {
    pub const OK: Self = Self("ok");
    pub const fn unavailable(reason: UnavailableReason) -> Self {
        Self(reason.code())
    }
    fn contract(code: &str) -> Self {
        Self(contract_code(code))
    }
}
/// Contract error codes; anything else folds into one fixed value so that a new
/// code cannot widen the label set before it is listed here.
fn contract_code(code: &str) -> &'static str {
    match code {
        "unauthorized" => "unauthorized",
        "wrong_key_type" => "wrong_key_type",
        "project_unavailable" => "project_unavailable",
        "invalid_payload" => "invalid_payload",
        "payload_too_large" => "payload_too_large",
        "unsupported_media_type" => "unsupported_media_type",
        "request_timeout" => "request_timeout",
        "rate_limited" => "rate_limited",
        "quota_exceeded" => "quota_exceeded",
        "event_conflict" => "event_conflict",
        "invalid_occurred_at" => "invalid_occurred_at",
        "event_too_old" => "event_too_old",
        "hostname_not_allowed" => "hostname_not_allowed",
        "event_name_blocked" => "event_name_blocked",
        "diagnostic_token_invalid" => "diagnostic_token_invalid",
        "not_found" => "not_found",
        "temporarily_unavailable" => "temporarily_unavailable",
        _ => OTHER,
    }
}
const OTHER: &str = "other";
pub(super) fn respond(status: u16, reason: ResponseReason, value: Value) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    metrics::counter!("ingest_responses_total", "status" => status.as_str().to_owned(), "reason" => reason.0).increment(1);
    let mut response = (status, Json(&value)).into_response();
    if status.is_client_error() || status.is_server_error() {
        response
            .extensions_mut()
            .insert(super::request_id::ErrorBody(value));
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn message(code: &str) -> &'static str {
    match code {
        "wrong_key_type" => {
            "Credential used in the wrong channel. Revoke any backend key exposed publicly."
        }
        "unauthorized" => "Invalid credentials.",
        "project_unavailable" => "Project unavailable.",
        "quota_exceeded" => "Ingestion is currently unavailable for this plan.",
        "rate_limited" => "Too many events. Retry later.",
        "temporarily_unavailable" => "Temporarily unavailable. Retry later.",
        "request_timeout" => "Request body timed out.",
        "payload_too_large" => "Payload too large.",
        "unsupported_media_type" => "Unsupported content type or encoding.",
        "not_found" => "Route not found.",
        "event_conflict" => "Event identifier conflicts with an earlier event.",
        "diagnostic_token_invalid" => "Diagnostic token invalid.",
        _ => "Event rejected. Check the payload.",
    }
}

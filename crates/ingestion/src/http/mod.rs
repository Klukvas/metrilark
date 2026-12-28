//! HTTP preparation only: production adapters must supply CP and journal writer.
//! CORS and request-id generation belong to Caddy; this router never logs input.
mod auth;
mod body;
mod body_budget;
pub mod control;
mod diagnostic;
mod drain;
pub mod outcome;
mod overload;
mod rate;
mod request_id;
mod response;
pub mod sdk_seen;
mod shedding;
mod visitor;
pub use visitor::HttpConfig;
#[cfg(any(test, feature = "test-hooks"))]
pub mod fake;
#[cfg(test)]
pub(crate) mod tests;

use crate::{
    Rejection,
    fingerprint::Keyring,
    journal::{
        Candidate, EventOutcome, EventResult, IngestContext, JournalWriter, RefusalCode,
        UnavailableReason, VisitorInput, WriteInput,
    },
    validation::{EVENT_LIMIT, EventValidator, split_body, unique_json},
};
use axum::{
    Router,
    extract::{Request, State},
    response::{IntoResponse, Response},
    routing::post,
};
pub use body::{BODY_TIMEOUT, INFLIGHT_BODY_BYTES};
pub use control::{
    CACHE_TTL, ControlPlane, Credential, DiagnosticBindingMismatch, DiagnosticLookup,
    DiagnosticOutcome, DiagnosticReserve, DiagnosticTokenStatus, EntitlementState, KeyChannel,
    Lookup, PlanEntitlements, ProjectState, RequestAdmission, Resolved, STALE_IF_ERROR_TTL,
};
use outcome::{Answered, OutcomeScope, Refused};
use response::HttpError;
pub use response::Scope;
use std::sync::Arc;
use tokio::{sync::Semaphore, time::Instant};

pub const EVENTS_PATH: &str = "/v1/events";
/// ADR-0010 п. 2: an authorized backend-key request carrying `Origin` or
/// `Sec-Fetch-Site`. No labels: which key it was lives in `browser_use_seen_at`.
pub const BROWSER_USE_TOTAL: &str = "ingest_backend_key_browser_use_total";

struct HttpState<W, C> {
    writer: Arc<W>,
    control: Arc<C>,
    keyring: Keyring,
    validator: EventValidator,
    bodies: Arc<body_budget::BodyBudget>,
    config: HttpConfig,
    ua: crate::ua::UaParser,
    rates: Arc<crate::admission::RateLimits>,
}
impl<W, C> std::fmt::Debug for HttpState<W, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HttpState([redacted])")
    }
}

/// No fake/default admission is constructed here. Missing witnesses fail closed.
/// Both JSON/header and simple browser text/plain/?pid routes share one handler.
pub fn ingest_router<W, C>(
    writer: Arc<W>,
    control: Arc<C>,
    keyring: Keyring,
) -> Result<Router, Rejection>
where
    W: JournalWriter + 'static,
    C: ControlPlane + 'static,
{
    ingest_router_with_config(writer, control, keyring, HttpConfig::default())
}

pub fn ingest_router_with_config<W, C>(
    writer: Arc<W>,
    control: Arc<C>,
    keyring: Keyring,
    config: HttpConfig,
) -> Result<Router, Rejection>
where
    W: JournalWriter + 'static,
    C: ControlPlane + 'static,
{
    let protection = config.clone();
    let rates = Arc::new(crate::admission::RateLimits::default());
    rates.start_maintenance();
    control.attach_rate_limits(Arc::downgrade(&rates));
    let bodies = Arc::new(body_budget::BodyBudget::new(INFLIGHT_BODY_BYTES));
    #[cfg(test)]
    let bodies = config.test_body_budget.clone().unwrap_or(bodies);
    let state = Arc::new(HttpState {
        writer,
        control,
        keyring,
        validator: EventValidator::new()?,
        rates,
        config,
        ua: crate::ua::UaParser::new()?,
        bodies,
    });
    let router = Router::new()
        .route(EVENTS_PATH, post(handle::<W, C>))
        .fallback(not_found)
        .method_not_allowed_fallback(not_found)
        .with_state(state);
    // Correlation surrounds overload protection so its refusals carry the same
    // validated Caddy id as handler and fallback errors.
    Ok(overload::protect(router, &protection)
        .layer(axum::middleware::from_fn_with_state(
            Arc::new(Semaphore::new(drain::DRAIN_CAPACITY)),
            drain::include,
        ))
        .layer(axum::middleware::from_fn(request_id::include)))
}
async fn not_found() -> Response {
    HttpError::new(404, "not_found").into_response()
}

async fn handle<W, C>(State(state): State<Arc<HttpState<W, C>>>, request: Request) -> Response
where
    W: JournalWriter,
    C: ControlPlane,
{
    match process(&state, request).await {
        Ok(response) => response,
        Err(error) => error.render(state.config.retry_jitter.as_ref()),
    }
}
/// `after_body`: the second phase, after the snapshot expired during the body
/// read. A public identifier goes through the adapter's cache again (it may be
/// served stale on a failed read); a backend key always re-reads primary.
/// Before the body, a public identifier and a backend key both go through
/// their failed-search gate: only the adapter knows whether a cache answers
/// it (ADR-0004 п. 5, 2-37, SEC-01). After the body, the key is already known.
async fn lookup<W, C: ControlPlane>(
    state: &HttpState<W, C>,
    credential: &Credential,
    after_body: bool,
    ip: Option<std::net::IpAddr>,
) -> Result<Resolved, HttpError> {
    // The sampler cut is read only for a gated search.
    let gated = !(after_body && credential.channel == KeyChannel::Backend);
    let snapshot = gated
        .then(|| state.control.admission_snapshot().ok().flatten())
        .flatten();
    let gate = match credential.channel {
        KeyChannel::Public => {
            crate::admission::PublicIdGate::new(state.rates.clone(), ip, snapshot)
        }
        KeyChannel::Backend => {
            crate::admission::PublicIdGate::backend(state.rates.clone(), ip, snapshot)
        }
    };
    resolve(state.control.as_ref(), credential, after_body, &gate).await
}
async fn resolve<C: ControlPlane>(
    control: &C,
    credential: &Credential,
    after_body: bool,
    gate: &crate::admission::PublicIdGate,
) -> Result<Resolved, HttpError> {
    let result = tokio::time::timeout(std::time::Duration::from_millis(500), async {
        match credential.channel {
            KeyChannel::Backend if after_body => control.refresh(credential).await,
            KeyChannel::Backend | KeyChannel::Public => {
                control.lookup_gated(credential, gate).await
            }
        }
    })
    .await;
    match result {
        Ok(Lookup::Resolved(resolved)) if !resolved.matches(credential) => {
            Err(HttpError::unauthorized())
        }
        Ok(Lookup::Resolved(resolved)) if resolved.fresh(control.now()) => Ok(resolved),
        Ok(Lookup::Unknown) => Err(HttpError::unauthorized()),
        // Never served stale: a backend key past its TTL (or marked stale), or a
        // public identifier/plan past its stale-if-error window, closes with 503;
        // so does a key the adapter knew lately whose record ran out.
        Ok(Lookup::Resolved(_) | Lookup::Expired) => {
            Err(HttpError::unavailable(expired_cache(credential)))
        }
        Ok(Lookup::PlanUnavailable { stale }) => Err(HttpError::unavailable(if stale {
            UnavailableReason::StaleIfErrorPlan
        } else {
            UnavailableReason::PlanCacheMissing
        })),
        Ok(Lookup::Limited(refusal)) => Err(rate::failed_lookup_refused(
            match credential.channel {
                KeyChannel::Backend => crate::admission::LookupKind::BackendKey,
                KeyChannel::Public => crate::admission::LookupKind::PublicId,
            },
            refusal,
        )),
        // A failed read after the body: the snapshot expired meanwhile.
        _ if after_body => Err(HttpError::unavailable(expired_cache(credential))),
        Err(_elapsed) => Err(HttpError::unavailable(UnavailableReason::CacheMissTimeout)),
        Ok(Lookup::Unavailable) => Err(HttpError::unavailable(UnavailableReason::CacheMissError)),
    }
}
fn expired_cache(credential: &Credential) -> UnavailableReason {
    match credential.channel {
        KeyChannel::Backend => UnavailableReason::BackendKeyTtlExpired,
        KeyChannel::Public => UnavailableReason::StaleIfErrorPublicId,
    }
}
/// ADR-0010 п. 2: a backend key seen with either header was used from a browser.
fn browser_signals(headers: &axum::http::HeaderMap) -> bool {
    headers.contains_key(axum::http::header::ORIGIN) || headers.contains_key("sec-fetch-site")
}
fn project(resolved: Resolved) -> Result<Resolved, HttpError> {
    if resolved.project_state != ProjectState::Active || resolved.organization_hold {
        return Err(HttpError::new(410, "project_unavailable"));
    }
    Ok(resolved)
}
fn environment_available(resolved: &Resolved) -> Result<(), HttpError> {
    if resolved.ingest_paused_at.is_some() {
        return Err(
            HttpError::refused(RefusalCode::QuotaExceeded, 300).scoped(quota_scope(resolved))
        );
    }
    Ok(())
}
async fn process<W: JournalWriter, C: ControlPlane>(
    state: &HttpState<W, C>,
    request: Request,
) -> Result<Response, HttpError> {
    let metadata = visitor::Metadata::capture(&request, &state.config);
    let query = request.uri().query().unwrap_or_default().to_owned();
    let (authorization, resolved) =
        rate::before_body(state, rate::prepare(&request), metadata.ip).await?;
    // The single outcome counting point: past it the request is in scope.
    let scope = OutcomeScope::of(&resolved.tenant);
    let source_class = resolved.tenant.source_class;
    let sdk_query = sdk_seen::parse_query(&query, source_class);
    // Same visitor UA the writer uses for `bill_class=bot` (decision.rs).
    let bot_ua = source_class == crate::SourceClass::PublicBrowser
        && metadata.device_type(&state.ua) == crate::ua::DeviceType::Bot;
    let diagnostic = authorization.diagnostic;
    let answer = admitted(state, request, authorization, resolved, metadata).await;
    outcome::count(
        state.config.outcomes.as_deref(),
        scope,
        &answer,
        state.control.now(),
    );
    if let Ok(answered) = &answer {
        observe_sdk_seen(
            state,
            scope,
            source_class,
            sdk_query,
            answered,
            diagnostic || !bot_ua,
        );
    }
    answer
        .map(|answered| answered.response)
        .map_err(|refused| refused.error)
}

/// Record a version after a 2xx with ≥1 non-bot accepted event (data-model).
/// Outside the configuration release list (or wrong name/class) → metric
/// `other` only; the bounded set never sees it. A listed version is counted
/// under its `major.minor` label and enters the set.
fn observe_sdk_seen<W, C>(
    state: &HttpState<W, C>,
    scope: OutcomeScope,
    source_class: crate::SourceClass,
    query: sdk_seen::SdkQuery,
    answered: &Answered,
    has_non_bot: bool,
) {
    let Some(set) = state.config.sdk_seen.as_deref() else {
        return;
    };
    if !answered.response.status().is_success()
        || answered.tally.events(outcome::Outcome::Accepted) == 0
        || !has_non_bot
    {
        return;
    }
    let version = match query {
        sdk_seen::SdkQuery::Absent => return,
        sdk_seen::SdkQuery::Other => {
            sdk_seen::observe_other();
            return;
        }
        sdk_seen::SdkQuery::Match(version) => version,
    };
    if !state.config.sdk_releases.contains(&version) {
        sdk_seen::observe_other();
        return;
    }
    sdk_seen::observe_release(&version);
    set.observe(sdk_seen::SdkSeenKey {
        project_id: scope.project_id,
        environment_id: scope.environment_id,
        source_class,
        version,
    });
}
async fn admitted<W: JournalWriter, C: ControlPlane>(
    state: &HttpState<W, C>,
    request: Request,
    authorization: auth::Authorization,
    resolved: Resolved,
    metadata: visitor::Metadata,
) -> Result<Answered, Refused> {
    // OpenAPI / 3-06: format/CRC/lookup before pause and entitlement, so a
    // stranger's bad token cannot probe the pause, and a bound token still
    // gets the same 429 for pause and stopped plan.
    let diagnostic = if authorization.diagnostic {
        Some(
            diagnostic::bind(
                state,
                diagnostic::token(&request, authorization.credential.channel),
                &resolved,
                metadata.ip,
            )
            .await
            .map_err(Refused::unverified_token)?,
        )
    } else {
        None
    };
    environment_available(&resolved)?;
    if diagnostic.is_some() {
        // After a successful bind, no right to ingest stops diagnostics like
        // any other request (ADR-0004 п. 7), with the pause answer.
        entitled(&resolved, state.control.now())?;
    }
    // Only the presence is kept: the headers are gone once the body is read.
    let from_browser = browser_signals(request.headers());
    let body = body::read(
        request.into_body(),
        state.bodies.clone(),
        resolved.tenant.organization_id,
    )
    .await
    .map_err(|error| match diagnostic {
        Some(_) => Refused::covering(1)(error),
        None => Refused::from(error),
    })?;
    // Recheck after the full body: a backend key may cross its revocation TTL
    // during the eight-second read. Never send an expired scope to the writer.
    let mut resolved = if resolved.fresh(state.control.now()) {
        resolved
    } else {
        project(lookup(state, &authorization.credential, true, metadata.ip).await?)?
    };
    environment_available(&resolved)?;
    if diagnostic.is_some() {
        entitled(&resolved, state.control.now())?;
    }
    let valid_until = resolved
        .valid_until(state.control.now())
        .ok_or_else(|| HttpError::unavailable(expired_cache(&authorization.credential)))?;
    if resolved.key_channel == KeyChannel::Backend {
        if from_browser {
            metrics::counter!(BROWSER_USE_TOTAL).increment(1);
        }
        state.control.key_used(&resolved, from_browser);
    }
    // Attach the authorization evidence before preparing any bound candidate.
    resolved.context = Arc::new(IngestContext {
        cp_valid_until: valid_until,
        ingest_paused_at: resolved.ingest_paused_at,
        ..resolved.context.as_ref().clone()
    });
    let project_id = resolved.tenant.project_id;
    let answer = finish(state, resolved, &body, metadata, diagnostic).await;
    if let Some(token_id) = diagnostic {
        // Lookup/reserve already wrote last_outcome for token-status 400s.
        let already = matches!(
            &answer,
            Err(refused)
                if refused.events == 0 && refused.error.code() == "diagnostic_token_invalid"
        );
        if !already {
            diagnostic::report_outcome(
                state,
                token_id,
                project_id,
                diagnostic::answer_outcome(&answer),
            );
        }
    }
    answer
}
async fn finish<W: JournalWriter, C: ControlPlane>(
    state: &HttpState<W, C>,
    resolved: Resolved,
    body: &body::BodyRead,
    metadata: visitor::Metadata,
    diagnostic: Option<uuid::Uuid>,
) -> Result<Answered, Refused> {
    let raw = split_body(&body.bytes).map_err(HttpError::from)?;
    if diagnostic.is_some() && (raw.is_batch || raw.events.len() != 1) {
        return Err(Refused::unverified_token(HttpError::new(
            400,
            "diagnostic_token_invalid",
        )));
    }
    metrics::counter!("ingest_input_events_total").increment(raw.events.len() as u64);
    let mut resolved = resolved;
    let mut budget = None;
    for attempt in 0..3 {
        let (current, snapshot) = state.control.recheck_admission(resolved);
        resolved = current;
        if let Some(reason) = resolved.budget_refusal {
            return Err(Refused::covering(raw.events.len())(HttpError::unavailable(
                reason,
            )));
        }
        let admitted = admission(
            &resolved,
            state.control.now(),
            raw.events.len(),
            diagnostic.is_some(),
        );
        if !rate::events(
            state,
            &resolved,
            metadata.ip,
            raw.events.len(),
            diagnostic.is_some(),
            admitted.is_ok(),
            snapshot.clone(),
        )
        .map_err(Refused::covering(raw.events.len()))?
        {
            if attempt == 2 {
                return Err(Refused::covering(raw.events.len())(HttpError::unavailable(
                    UnavailableReason::BudgetSnapshotStale,
                )));
            }
            continue;
        }
        admitted.map_err(Refused::covering(raw.events.len()))?;
        budget = snapshot.ok().flatten();
        break;
    }
    let candidates: Vec<_> = raw
        .events
        .iter()
        .enumerate()
        .map(|(index, raw)| {
            candidate(
                state,
                &resolved,
                index as u16,
                raw.get(),
                metadata.origin.as_deref(),
                diagnostic.is_some(),
            )
        })
        .collect();
    if let Some(token_id) = diagnostic {
        for candidate in &candidates {
            if candidate.prepared.is_err() {
                continue;
            }
            let event_id = candidate
                .event_id
                .as_deref()
                .ok_or_else(|| HttpError::new(400, "diagnostic_token_invalid"))
                .map_err(Refused::unverified_token)?;
            diagnostic::reserve(state, token_id, &resolved, event_id)
                .await
                .map_err(|error| match error.code() {
                    "temporarily_unavailable" => Refused::covering(1)(error),
                    _ => Refused::unverified_token(error),
                })?;
        }
    }
    let visitor = metadata.prepare(&state.ua);
    // After the refusals of the whole request and before the journal: a shed
    // signal is answered like an accepted one, so no client retries it.
    let (candidates, shed) = shedding::split(
        candidates,
        budget.as_ref(),
        resolved.tenant.organization_id,
        resolved.tenant.source_class,
        state.control.now(),
    );
    let signals = candidates
        .iter()
        .filter(|candidate| candidate.is_signal())
        .map(|candidate| candidate.index)
        .collect();
    let mut output = write(
        state,
        &resolved,
        body.completed,
        candidates,
        visitor,
        diagnostic.is_some(),
    )
    .await
    .map_err(|error| error.scoped(quota_scope(&resolved)))
    .map_err(Refused::covering(raw.events.len()))?;
    output.extend(shed);
    output.sort_by_key(|result| result.index);
    let tally = outcome::Tally::of_request(&output, &signals);
    let response = response::events(
        output,
        raw.batch_id,
        raw.is_batch,
        resolved.tenant.source_class,
    );
    record_ack_latency(response.status(), body.completed);
    Ok(Answered { response, tally })
}
fn record_ack_latency(status: axum::http::StatusCode, completed: Instant) {
    if status.is_success() || status == axum::http::StatusCode::CONFLICT {
        metrics::histogram!("ingest_ack_duration_seconds")
            .record(completed.elapsed().as_secs_f64());
    }
}
/// The right to ingest at `now`: expired trial, inactive subscription and the
/// like are a quota stop for every class of request.
fn entitled(resolved: &Resolved, now: chrono::DateTime<chrono::Utc>) -> Result<(), HttpError> {
    // A contradictory entitlement snapshot (trial/past_due without `stops_at`) is a
    // consistency error that an operator clears (15 s), not a missing plan cache.
    if !resolved.plan.valid(now) {
        return Err(HttpError::unavailable(
            UnavailableReason::CpSnapshotInconsistent,
        ));
    }
    if !resolved.plan.allows(now) {
        return Err(
            HttpError::refused(RefusalCode::QuotaExceeded, 300).scoped(quota_scope(resolved))
        );
    }
    Ok(())
}
fn admission(
    resolved: &Resolved,
    now: chrono::DateTime<chrono::Utc>,
    count: usize,
    diagnostic: bool,
) -> Result<(), HttpError> {
    entitled(resolved, now)?;
    // Window stop point does not apply to diagnostics (ADR-0004 п. 7).
    if !diagnostic
        && resolved.tenant.source_class == crate::SourceClass::PublicBrowser
        && let Some(crate::journal::Step6Witness::Quota { check, .. }) = &resolved.context.step6
        && check.stopped_at(now).map_err(HttpError::unavailable)?
    {
        return Err(
            HttpError::refused(RefusalCode::QuotaExceeded, 300).scoped(quota_scope(resolved))
        );
    }
    match resolved.admission {
        Some(RequestAdmission::Admitted { max_events }) if count <= max_events => Ok(()),
        Some(RequestAdmission::Refused { code, retry_after }) => {
            Err(HttpError::refused(code, retry_after).scoped(refusal_scope(code, resolved)))
        }
        // No admission grant (2-03 seam) or a request larger than the grant:
        // closed rather than a silent default; same reason as the writer's step 6.
        _ => Err(HttpError::unavailable(
            UnavailableReason::AdmissionGrantMissing,
        )),
    }
}
fn refusal_scope(code: RefusalCode, resolved: &Resolved) -> Scope {
    match code {
        RefusalCode::RateLimited => Scope::Organization,
        RefusalCode::QuotaExceeded => quota_scope(resolved),
        RefusalCode::ProjectUnavailable => Scope::Project,
    }
}
fn quota_scope(resolved: &Resolved) -> Scope {
    match resolved.tenant.env_kind {
        crate::journal::EnvKind::Production => Scope::Organization,
        crate::journal::EnvKind::Staging => Scope::Environment,
    }
}
fn candidate<W, C>(
    state: &HttpState<W, C>,
    resolved: &Resolved,
    index: u16,
    raw: &str,
    origin: Option<&str>,
    diagnostic: bool,
) -> Candidate {
    let event = state
        .validator
        .validate(raw, resolved.tenant.source_class)
        .and_then(|event| {
            // The token tests an integration with an event. A signal has the
            // same class, and the worker tells the two apart by its fields.
            if diagnostic && event.engagement().is_some() {
                return Err(crate::Rejection::invalid());
            }
            Ok(event)
        });
    match event {
        Ok(event) => Candidate::prepare(
            index,
            &event,
            &resolved.tenant,
            &resolved.context,
            &state.keyring,
            origin,
        ),
        Err(rejection) => Candidate {
            index,
            event_id: readable_event_id(raw),
            prepared: Err(rejection),
        },
    }
}
fn readable_event_id(raw: &str) -> Option<String> {
    if raw.len() > EVENT_LIMIT {
        return None;
    }
    unique_json(raw)
        .ok()?
        .get("event_id")?
        .as_str()
        .filter(|id| {
            (16..=64).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
        .map(str::to_owned)
}
async fn write<W: JournalWriter, C>(
    state: &HttpState<W, C>,
    resolved: &Resolved,
    completed: Instant,
    candidates: Vec<Candidate>,
    visitor_input: VisitorInput,
    diagnostic: bool,
) -> Result<Vec<EventResult>, HttpError> {
    let (passing, early): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .partition(|candidate| candidate.prepared.is_ok());
    let mut results: Vec<_> = early
        .into_iter()
        .filter_map(|candidate| {
            candidate.prepared.err().map(|rejection| EventResult {
                index: candidate.index,
                event_id: candidate.event_id,
                outcome: EventOutcome::Rejected(rejection),
            })
        })
        .collect();
    if !passing.is_empty() {
        let output = state
            .writer
            .write(WriteInput {
                body_completed: completed,
                tenant: resolved.tenant.clone(),
                context: resolved.context.clone(),
                visitor_input,
                candidates: passing,
                diagnostic,
            })
            .await
            .map_err(|error| match error {
                crate::journal::WriteError::Refused { code, retry_after } => {
                    HttpError::refused(code, retry_after).scoped(refusal_scope(code, resolved))
                }
                error => HttpError::from(error),
            })?;
        results.extend(output.events);
    }
    Ok(results)
}

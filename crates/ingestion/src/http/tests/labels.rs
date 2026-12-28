//! Every metric name and label value the HTTP layer emits belongs to an explicit
//! closed list (ADR-0001 §11): no project, organization, environment, key,
//! `event_id` or fragment of the input ever becomes a label.
use super::{super::*, support::*};
use crate::{
    SourceClass,
    http::outcome::{
        FlushKind, OutcomeCounters, OutcomeReport, OutcomeReporter, OutcomeScope, OutcomeSink,
        ReportError, Tally,
    },
    http::sdk_seen::{
        SdkSeenKey, SdkSeenReport, SdkSeenReporter, SdkSeenSet, SdkSeenSink, SdkVersion,
        observe_other,
    },
    journal::{AuthorizedTenant, EventOutcome, EventResult},
    retry::FixedJitter,
    validation::BODY_LIMIT,
};
use axum::{body::Body, http::Request};
use metrics::{
    Counter, CounterFn, Gauge, Histogram, Key, KeyName, Metadata, Recorder, SharedString, Unit,
};
use serde_json::json;
use std::sync::Mutex;

/// (metric name, sorted labels, increment); gauges and histograms record 0.
pub type Sample = (String, Vec<(String, String)>, u64);

/// Records every metric kind, not only counters, so that no name escapes the list.
#[derive(Clone, Default)]
pub struct MetricLog(Arc<Mutex<Vec<Sample>>>);
struct Sink {
    sample: (String, Vec<(String, String)>),
    log: MetricLog,
}
impl CounterFn for Sink {
    fn increment(&self, value: u64) {
        self.log.push(&self.sample, value);
    }
    fn absolute(&self, _: u64) {}
}
impl MetricLog {
    fn push(&self, (name, labels): &(String, Vec<(String, String)>), value: u64) {
        let sample = (name.clone(), labels.clone(), value);
        self.0.lock().expect("samples").push(sample);
    }
    fn key(key: &Key) -> (String, Vec<(String, String)>) {
        let mut labels: Vec<_> = key
            .labels()
            .map(|label| (label.key().to_owned(), label.value().to_owned()))
            .collect();
        labels.sort();
        (key.name().to_owned(), labels)
    }
    pub fn samples(&self) -> Vec<Sample> {
        self.0.lock().expect("samples").clone()
    }
    /// Sum of increments per label set of one counter.
    pub fn counts(&self, name: &str) -> std::collections::BTreeMap<Vec<(String, String)>, u64> {
        self.samples()
            .into_iter()
            .filter(|(sample, _, _)| sample == name)
            .fold(Default::default(), |mut totals, (_, labels, value)| {
                *totals.entry(labels).or_default() += value;
                totals
            })
    }
}
impl Recorder for MetricLog {
    fn describe_counter(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_gauge(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_histogram(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn register_counter(&self, key: &Key, _: &Metadata<'_>) -> Counter {
        Counter::from_arc(Arc::new(Sink {
            sample: Self::key(key),
            log: self.clone(),
        }))
    }
    fn register_gauge(&self, key: &Key, _: &Metadata<'_>) -> Gauge {
        self.push(&Self::key(key), 0);
        Gauge::noop()
    }
    fn register_histogram(&self, key: &Key, _: &Metadata<'_>) -> Histogram {
        self.push(&Self::key(key), 0);
        Histogram::noop()
    }
}

/// Every name the HTTP layer and its outcome report emit; the scenario below
/// produces each of them, so a name cannot stay on the list unexercised.
const NAMES: [&str; 19] = [
    "ingest_responses_total",
    "ingest_events_total",
    "ingest_input_events_total",
    "ingest_event_rejections_total",
    "ingest_event_flags_total",
    "ingest_rejected_total",
    "ingest_visitor_missing_ip_total",
    "ingest_cleaner_mismatch_total",
    "ingest_body_read_duration_seconds",
    "ingest_ack_duration_seconds",
    "ingest_backend_key_browser_use_total",
    "ingest_outcome_dropped_total",
    "ingest_outcome_last_dropped_total",
    "ingest_report_last_success_timestamp",
    "ingest_failed_lookup_refusals_total",
    "ingest_sdk_total",
    "sdk_seen_last_success_timestamp",
    "sdk_seen_overflow_total",
    "sdk_seen_skipped_total",
];
/// (label, value) pairs the typical requests below may produce.
const LABELS: &[(&str, &str)] = &[
    ("status", "202"),
    ("status", "400"),
    ("status", "401"),
    ("status", "403"),
    ("status", "404"),
    ("status", "410"),
    ("status", "413"),
    ("status", "415"),
    ("status", "429"),
    ("status", "503"),
    ("reason", "ok"),
    ("reason", "unauthorized"),
    ("reason", "wrong_key_type"),
    ("reason", "not_found"),
    ("reason", "project_unavailable"),
    ("reason", "payload_too_large"),
    ("reason", "unsupported_media_type"),
    ("reason", "quota_exceeded"),
    ("reason", "rate_limited"),
    ("reason", "cache_miss_error"),
    ("reason", "journal_full"),
    ("reason", "invalid_payload"),
    // `ingest_rejected_total`.
    ("reason", "query_too_long"),
    ("channel", "unknown"),
    // `ingest_outcome_dropped_total` and `ingest_outcome_last_dropped_total`.
    ("reason", "unknown_code"),
    ("reason", "overflow"),
    ("reason", "expired"),
    ("reason", "ambiguous"),
    ("reason", "shutdown"),
    ("result", "accepted"),
    ("result", "duplicate"),
    ("result", "conflict"),
    ("result", "rejected"),
    ("result", "shed"),
    ("code", "invalid_payload"),
    ("code", "payload_too_large"),
    ("code", "invalid_occurred_at"),
    ("code", "event_too_old"),
    ("code", "hostname_not_allowed"),
    ("code", "event_name_blocked"),
    ("code", "other"),
    ("source_class", "public_browser"),
    ("source_class", "trusted_server"),
    ("flag", "clock_skew"),
    ("flag", "late"),
    ("flag", "business_key_duplicate"),
    ("flag", "replay_suspected"),
    // `ingest_failed_lookup_refusals_total`.
    ("kind", "public_id"),
    ("kind", "backend_key"),
    ("scope", "ip_prefix"),
    // `ingest_sdk_total` — closed label set; no raw version string.
    ("sdk", "other"),
];

fn with(h: &Harness, change: impl FnOnce(&mut Resolved)) {
    let mut scope = resolved(h.resolved.tenant.source_class);
    change(&mut scope);
    h.update(scope);
}
async fn status(h: &Harness, req: Request<Body>) -> u16 {
    call(&h.router, req).await.0
}

/// Success, a batch with every outcome, and each refusal status once.
async fn typical_requests(trusted: &Harness, browser: &Harness) {
    let mut first = event();
    first["business_key"] = json!("order-private-marker");
    assert_eq!(trusted.send(first.clone()).await.0, 202);
    let mut conflict = first.clone();
    conflict["name"] = json!("private-name-marker");
    let mut business = first.clone();
    business["event_id"] = json!("019a0015-0000-7000-8000-00000000000b");
    let mut too_old = event();
    too_old["event_id"] = json!("019a0015-0000-7000-8000-00000000000c");
    too_old["occurred_at"] = json!(now() - chrono::Duration::days(4));
    let invalid = json!({"schema_version": 1, "event_id": "private-id-marker-0001"});
    let batch = json!({"events": [first, conflict, business, too_old, invalid]});
    let (status_code, _, body) = trusted.send(batch).await;
    assert_eq!(status_code, 202);
    let outcomes: Vec<_> = (0..5)
        .map(|i| body["results"][i]["status"].clone())
        .collect();
    assert_eq!(
        outcomes,
        ["duplicate", "conflict", "duplicate", "rejected", "rejected"]
    );
    assert_eq!(browser.send(event()).await.0, 202);
    refusals(trusted).await;
    failed_searches(browser).await;
}
/// Unknown public identifiers past the prefix failure budget (2-37); this
/// fake has no caches, so each lookup counts as a primary search.
async fn failed_searches(h: &Harness) {
    h.control.set_lookup(Lookup::Unknown);
    for _ in 0..11 {
        assert_eq!(h.send(event()).await.0, 401);
    }
    assert_eq!(h.send(event()).await.0, 429);
}
async fn refusals(h: &Harness) {
    let source = SourceClass::TrustedServer;
    // A backend key used from a browser, and a query past its limit.
    let mut fresh = event();
    fresh["event_id"] = json!("019a0015-0000-7000-8000-00000000000d");
    let mut from_browser = request(source, fresh.to_string());
    let origin = "https://private-origin.example".parse().expect("header");
    from_browser.headers_mut().insert("origin", origin);
    assert_eq!(status(h, from_browser).await, 202);
    let long = format!("{EVENTS_PATH}?private={}", "x".repeat(8 * 1024));
    let oversized = Request::builder().method("POST").uri(long);
    let oversized = oversized.body(Body::empty()).expect("request");
    assert_eq!(status(h, oversized).await, 400);
    h.control.set_lookup(Lookup::Unknown);
    assert_eq!(h.send(event()).await.0, 401);
    let mut wrong = request(source, event().to_string());
    let header = "mlk_prod_sk_private".parse().expect("header");
    wrong.headers_mut().insert("x-metrilark-project", header);
    assert_eq!(status(h, wrong).await, 403);
    let stray = Request::builder().uri("/private-path").body(Body::empty());
    assert_eq!(status(h, stray.expect("request")).await, 404);
    with(h, |scope| scope.organization_hold = true);
    assert_eq!(h.send(event()).await.0, 410);
    with(h, |_| ());
    let oversized = request(source, "x".repeat(BODY_LIMIT + 1));
    assert_eq!(status(h, oversized).await, 413);
    let mut html = request(source, event().to_string());
    let media = "text/html".parse().expect("header");
    html.headers_mut().insert("content-type", media);
    assert_eq!(status(h, html).await, 415);
    with(h, |scope| scope.ingest_paused_at = Some(now()));
    assert_eq!(h.send(event()).await.0, 429);
    h.control.set_lookup(Lookup::Unavailable);
    assert_eq!(h.send(event()).await.0, 503);
    with(h, |scope| {
        scope.budget_refusal = Some(UnavailableReason::JournalFull)
    });
    assert_eq!(h.send(event()).await.0, 503);
}

/// Answers as scripted, then accepts.
struct Scripted(Mutex<Vec<Result<(), ReportError>>>);
impl OutcomeSink for Scripted {
    async fn report(&self, _: &str, _: &OutcomeReport) -> Result<(), ReportError> {
        self.0.lock().expect("script").pop().unwrap_or(Ok(()))
    }
}

/// Every way the outcome report counts, drops and reports: success, an
/// ambiguous result, rows past the horizon, a code outside the list, a
/// request that ends after the shutdown, and a full buffer.
async fn outcome_reporting(counters: &Arc<OutcomeCounters>, tenant: &AuthorizedTenant) {
    let scope = OutcomeScope::of(tenant);
    // Popped from the end: accepted, then ambiguous; the shutdown is accepted.
    let script = vec![Err(ReportError::Ambiguous), Ok(())];
    let sink = Scripted(Mutex::new(script));
    let reporter = OutcomeReporter::new(counters.clone(), sink, "ingest-a").expect("instance");
    reporter.flush(FlushKind::Full, now()).await;
    let unlisted = Tally::of_events(&[EventResult {
        index: 0,
        event_id: None,
        outcome: EventOutcome::Rejected(crate::Rejection::new(400, "private-code-marker")),
    }]);
    counters.record(scope, &unlisted, now());
    let rejected = Tally::request(outcome::Outcome::RateLimited, 2);
    counters.record(scope, &rejected, now() - chrono::Duration::hours(3));
    counters.record(scope, &rejected, now());
    reporter.flush(FlushKind::Full, now()).await;
    // The shutdown closes the counters: a request that ends after it is
    // dropped and counted.
    reporter.drain().await;
    counters.record(scope, &rejected, now());
    let full = OutcomeCounters::with_limits(1, 1);
    for project in [1, 2] {
        let other = OutcomeScope {
            project_id: uuid::Uuid::from_u128(project),
            ..scope
        };
        full.record(other, &rejected, now());
    }
}

struct SdkScripted(Mutex<Vec<Result<u32, ReportError>>>);
impl SdkSeenSink for SdkScripted {
    async fn report(&self, _: &str, _: &SdkSeenReport) -> Result<u32, ReportError> {
        self.0.lock().expect("script").pop().unwrap_or(Ok(0))
    }
}

async fn sdk_seen_reporting(tenant: &AuthorizedTenant) {
    let set = Arc::new(SdkSeenSet::with_limit(1));
    let key = SdkSeenKey {
        project_id: tenant.project_id,
        environment_id: tenant.environment_id,
        source_class: tenant.source_class,
        version: SdkVersion {
            sdk_name: match tenant.source_class {
                SourceClass::PublicBrowser => "browser",
                SourceClass::TrustedServer => "node",
            },
            major: 0,
            minor: 1,
            patch: 0,
        },
    };
    set.observe(key);
    set.observe(SdkSeenKey {
        project_id: uuid::Uuid::from_u128(99),
        ..key
    });
    // Version outside the configuration release list → closed `other` only.
    observe_other();
    let sink = SdkScripted(Mutex::new(vec![Ok(2)]));
    let reporter = SdkSeenReporter::new(set, sink, "sdk-a").expect("instance");
    reporter.flush(now()).await;
}

pub(crate) async fn emit_documented_http_metrics() {
    // With the outcome counters on, as 3-06 will run it.
    let counters = Arc::new(OutcomeCounters::new());
    let counted = |source| {
        let config = HttpConfig {
            retry_jitter: Arc::new(FixedJitter::Center),
            outcomes: Some(counters.clone()),
            ..HttpConfig::default()
        };
        Harness::with_config(resolved(source), config)
    };
    let trusted = counted(SourceClass::TrustedServer);
    let browser = counted(SourceClass::PublicBrowser);
    typical_requests(&trusted, &browser).await;
    outcome_reporting(&counters, &trusted.resolved.tenant).await;
    sdk_seen_reporting(&trusted.resolved.tenant).await;
}

#[tokio::test]
async fn every_metric_name_and_label_value_is_on_the_closed_list() {
    let log = MetricLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    emit_documented_http_metrics().await;
    let samples = log.samples();
    assert!(!samples.is_empty());
    for (name, labels, _) in &samples {
        assert!(NAMES.contains(&name.as_str()), "unlisted metric {name}");
        for (key, value) in labels {
            let pair = (key.as_str(), value.as_str());
            assert!(LABELS.contains(&pair), "{name}: unlisted label {pair:?}");
        }
    }
    for name in NAMES {
        let seen = samples.iter().any(|(sample, _, _)| sample == name);
        assert!(seen, "{name} is on the list but was never emitted");
    }
    // The drop counters of the outcome report: every cause was produced.
    let reasons = |name: &str| -> Vec<String> {
        let labels = log.counts(name).into_keys().flatten();
        labels.map(|(_, value)| value).collect()
    };
    assert_eq!(
        reasons("ingest_outcome_dropped_total"),
        [
            "ambiguous",
            "expired",
            "overflow",
            "shutdown",
            "unknown_code"
        ]
    );
    assert_eq!(
        reasons("ingest_outcome_last_dropped_total"),
        ["overflow", "shutdown"]
    );
    let text = format!("{samples:?}");
    let tenant = &resolved(SourceClass::TrustedServer).tenant;
    let identifiers = [
        tenant.organization_id.to_string(),
        tenant.project_id.to_string(),
        tenant.environment_id.to_string(),
        tenant.organization_id.simple().to_string(),
        tenant.project_id.simple().to_string(),
        tenant.environment_id.simple().to_string(),
    ];
    let markers = [
        PUBLIC, BACKEND, "mlk_", ID, "019a0015", "private", "purchase", "order-",
    ];
    for marker in identifiers.iter().map(String::as_str).chain(markers) {
        assert!(!text.contains(marker), "{marker} leaked into a metric");
    }
}

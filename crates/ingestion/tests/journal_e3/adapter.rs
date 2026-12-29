//! The fixture batches through the product writer (`PgJournalWriter`): its key
//! request, the product resolver under the engine's locks, the insert plan,
//! the metrics and the mapping of engine errors onto 503 causes.
//!
//! The engine outcome of the same call keeps every scenario's engine-level
//! assertions; it is checked here against the response it was mapped to, so a
//! scenario fails when the adapter changes the cause or the persistence.
use crate::support::{Batch, Event, Harness, ORGANIZATION, Outcome, PROJECT, Written};
use chrono::{DateTime, Duration, Utc};
use metrilark_ingestion::SourceClass;
use metrilark_ingestion::journal::{
    AuthorizedTenant, BudgetSnapshot, Candidate, Coverage, DurabilityMode, EnvKind, EventOutcome,
    IngestContext, Step6Witness, TariffVersion, TimezoneState, VersionedTag, VisitorInput,
    WriteError, WriteInput, WriteOutput,
};
use metrilark_ingestion::journal_pg::{WriteFailure, WriteOutcome};
use metrilark_ingestion::pg_writer::{EngineTrace, PgJournalWriter, Traced};
use metrilark_ingestion::ua::{DeviceType, ParsedUa};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::time::Instant;

/// The kid fixture event keys are stored under (`fp_tag` rows of the fixture).
const EVENT_KID: u8 = 1;
/// Name of an event without a business key, as in the fixture payload.
const PLAIN_EVENT: &str = "page_view";

/// Set by the adapter reruns of `scripts/ci/journal_e3.py` and `journal_e4.py`.
pub fn enabled() -> bool {
    std::env::var_os("METRILARK_JOURNAL_ADAPTER").is_some()
}

pub async fn write(harness: &Harness, batch: &Batch, body_completed: Instant) -> Written {
    let writer = PgJournalWriter::new(harness.engine.clone(), harness.origin);
    reconcile(writer.write_traced(input(batch, body_completed)).await)
}

/// What `POST /v1/events` hands to the writer for this batch: an authorized
/// tenant, a context valid around the primary clock and prepared candidates.
pub fn input(batch: &Batch, body_completed: Instant) -> WriteInput {
    let now = Utc::now();
    let window = Coverage {
        from: now - Duration::days(1),
        until: now + Duration::days(1),
    };
    let tenant = AuthorizedTenant {
        organization_id: ORGANIZATION,
        project_id: PROJECT,
        environment_id: batch.environment,
        env_kind: EnvKind::Production,
        source_class: SourceClass::from_code(batch.source_class).expect("source class"),
        generation: 1,
    };
    let context = Arc::new(IngestContext {
        cp_version: 1,
        cp_valid_until: window.until,
        ingest_paused_at: None,
        coverage: window.clone(),
        config_version: 1,
        settings: Default::default(),
        tariff_versions: vec![TariffVersion {
            effective_from: window.from,
            version: 1,
        }],
        timezone: TimezoneState {
            timezone: chrono_tz::UTC,
            floor_date: None,
            floor_day_start: None,
            effective_at: None,
            pending: None,
        },
        salts: Vec::new(),
        budgets: BudgetSnapshot {
            coverage: window,
            available_record_bytes: usize::MAX,
            available_event_keys: 10_000,
            available_business_keys: 10_000,
            durability: DurabilityMode::Synchronous,
        },
        step6: Some(Step6Witness::Admitted {
            max_new_events: 100,
        }),
        current_kid: current_kid(batch),
    });
    let candidates = batch
        .events
        .iter()
        .enumerate()
        .map(|(index, event)| candidate(index, event, &tenant, &context))
        .collect();
    WriteInput {
        body_completed,
        tenant,
        context,
        // No address: the fixture tenant has no visitor and needs no salt.
        visitor_input: VisitorInput::new(None, None, unknown_agent()),
        candidates,
        diagnostic: false,
    }
}

fn candidate(
    index: usize,
    event: &Event,
    tenant: &AuthorizedTenant,
    context: &IngestContext,
) -> Candidate {
    let tag = |kid: u8, tag: [u8; 16]| VersionedTag {
        kid,
        fp_v: 1,
        cleaner_version: metrilark_ingestion::pii::CLEANER_VERSION,
        tag,
    };
    let business_tags = event.business.iter().flat_map(|business| {
        business
            .tags
            .iter()
            .map(|(kid, bytes)| tag(u8::try_from(*kid).expect("kid"), *bytes))
    });
    // The same fingerprint under every live kid: the stored kid and the current one.
    let mut event_tags = vec![tag(EVENT_KID, event.fp)];
    if context.current_kid != EVENT_KID {
        event_tags.push(tag(context.current_kid, event.fp));
    }
    Candidate::synthetic(
        u16::try_from(index).expect("batch index"),
        &event.id,
        event
            .business
            .as_ref()
            .map_or(PLAIN_EVENT, |business| business.name.as_str()),
        (event_tags, business_tags.collect()),
        tenant,
        context,
    )
}

/// The kid new keys of this batch are stored under: the last business tag's,
/// as the keyring lists its live kids oldest first.
fn current_kid(batch: &Batch) -> u8 {
    batch
        .events
        .iter()
        .filter_map(|event| event.business.as_ref()?.tags.last())
        .map(|(kid, _)| u8::try_from(*kid).expect("kid"))
        .max()
        .unwrap_or(EVENT_KID)
}

fn unknown_agent() -> ParsedUa {
    ParsedUa {
        browser_family: None,
        browser_major: None,
        os_family: None,
        os_major: None,
        device_type: DeviceType::Unknown,
    }
}

/// The scenario's engine-shaped result, once the response agrees with it.
fn reconcile(traced: Traced) -> Written {
    match (traced.response, traced.engine) {
        (
            Ok(output),
            EngineTrace::Acked {
                received_at,
                records_inserted,
                durability,
            },
        ) => Ok(WriteOutcome {
            output: outcomes(&output, received_at),
            received_at,
            records_inserted,
            durability,
        }),
        (
            Err(WriteError::Unavailable {
                reason,
                persistence,
            }),
            EngineTrace::Failed(error),
        ) => {
            let disposition = error.disposition();
            assert_eq!(
                (format!("{reason:?}"), format!("{persistence:?}")),
                (
                    format!("{:?}", disposition.reason),
                    format!("{:?}", disposition.persistence)
                ),
                "the adapter keeps the engine's cause and persistence: {error:?}"
            );
            Err(WriteFailure::Engine(error))
        }
        (response, engine) => {
            panic!("the product writer refused a fixture batch: {response:?} after {engine:?}")
        }
    }
}

fn outcomes(output: &WriteOutput, received_at: DateTime<Utc>) -> Vec<Outcome> {
    output
        .events
        .iter()
        .map(|event| match &event.outcome {
            EventOutcome::Accepted { accepted_at, .. } => {
                assert_eq!(*accepted_at, received_at, "accepted at the primary clock");
                Outcome::Accepted
            }
            EventOutcome::Duplicate {
                accepted_at,
                business_key_duplicate,
                ..
            } => Outcome::Duplicate {
                accepted_at: *accepted_at,
                business: *business_key_duplicate,
            },
            EventOutcome::Conflict => Outcome::Conflict,
            EventOutcome::Shed => panic!("the journal never sheds"),
            EventOutcome::Rejected(rejection) => {
                panic!("the product resolver rejected a fixture event: {rejection:?}")
            }
        })
        .collect()
}

type Totals = Arc<Mutex<BTreeMap<String, u64>>>;

/// Counter increments of this test process, by metric name.
struct Counted(Totals);

struct Total {
    name: String,
    totals: Totals,
}

impl metrics::CounterFn for Total {
    fn increment(&self, value: u64) {
        *self
            .totals
            .lock()
            .expect("totals")
            .entry(self.name.clone())
            .or_default() += value;
    }
    fn absolute(&self, _: u64) {}
}

impl metrics::Recorder for Counted {
    fn describe_counter(
        &self,
        _: metrics::KeyName,
        _: Option<metrics::Unit>,
        _: metrics::SharedString,
    ) {
    }
    fn describe_gauge(
        &self,
        _: metrics::KeyName,
        _: Option<metrics::Unit>,
        _: metrics::SharedString,
    ) {
    }
    fn describe_histogram(
        &self,
        _: metrics::KeyName,
        _: Option<metrics::Unit>,
        _: metrics::SharedString,
    ) {
    }
    fn register_counter(&self, key: &metrics::Key, _: &metrics::Metadata<'_>) -> metrics::Counter {
        metrics::Counter::from_arc(Arc::new(Total {
            name: key.name().to_owned(),
            totals: Arc::clone(&self.0),
        }))
    }
    fn register_gauge(&self, _: &metrics::Key, _: &metrics::Metadata<'_>) -> metrics::Gauge {
        metrics::Gauge::noop()
    }
    fn register_histogram(
        &self,
        _: &metrics::Key,
        _: &metrics::Metadata<'_>,
    ) -> metrics::Histogram {
        metrics::Histogram::noop()
    }
}

fn totals() -> &'static Totals {
    static TOTALS: OnceLock<Totals> = OnceLock::new();
    TOTALS.get_or_init(|| {
        let totals = Totals::default();
        metrics::set_global_recorder(Counted(Arc::clone(&totals)))
            .expect("one recorder per test process");
        totals
    })
}

/// Starts recording the product writer's counters. Call before the writes.
pub fn record_counters() {
    let _ = totals();
}

/// Everything `name` was incremented by since [`record_counters`].
pub fn counted(name: &str) -> u64 {
    totals()
        .lock()
        .expect("totals")
        .get(name)
        .copied()
        .unwrap_or_default()
}

use super::fake::*;
use super::*;
use crate::{
    SourceClass,
    fingerprint::{Key, Keyring},
    ua::{DeviceType, ParsedUa},
    validation::Event,
};
use chrono::{DateTime, Duration, Utc};
use std::sync::Arc;
use tokio::time::Instant;
use uuid::Uuid;

pub(super) fn instant() -> DateTime<Utc> {
    "2026-11-11T10:00:00.123000Z".parse().expect("UTC")
}
pub(super) fn ring(current: u8) -> Keyring {
    Keyring::new(
        current,
        vec![
            Key {
                kid: 1,
                bytes: vec![1; 32].into(),
            },
            Key {
                kid: 2,
                bytes: vec![2; 32].into(),
            },
        ],
    )
    .expect("keyring")
}
pub(super) fn tenant(source_class: SourceClass) -> AuthorizedTenant {
    AuthorizedTenant {
        organization_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
        environment_id: Uuid::from_u128(3),
        env_kind: EnvKind::Production,
        source_class,
        generation: 7,
    }
}
pub(super) fn ua() -> ParsedUa {
    ParsedUa {
        browser_family: None,
        browser_major: None,
        os_family: None,
        os_major: None,
        device_type: DeviceType::Unknown,
    }
}
pub(super) fn context() -> IngestContext {
    let coverage = Coverage {
        from: instant() - Duration::days(365),
        until: instant() + Duration::days(365),
    };
    IngestContext {
        cp_version: 1,
        // Pure journal fixtures use synthetic long-lived evidence so unrelated
        // timezone/window tests can move primary clocks. TTL tests override it.
        cp_valid_until: coverage.until,
        ingest_paused_at: None,
        coverage: coverage.clone(),
        config_version: 42,
        settings: crate::privacy::ProjectSettings::default(),
        tariff_versions: vec![TariffVersion {
            effective_from: coverage.from,
            version: 3,
        }],
        timezone: TimezoneState {
            timezone: chrono_tz::UTC,
            floor_date: None,
            floor_day_start: None,
            effective_at: None,
            pending: None,
        },
        salts: vec![],
        budgets: BudgetSnapshot {
            coverage,
            available_record_bytes: usize::MAX,
            available_event_keys: 100,
            available_business_keys: 100,
            durability: DurabilityMode::Synchronous,
        },
        step6: Some(Step6Witness::Admitted {
            max_new_events: 100,
        }),
        current_kid: 1,
    }
}
pub(super) fn event(id: &str, occurred: DateTime<Utc>, business: Option<&str>) -> Event {
    Event {
        schema_version: 1,
        event_id: id.into(),
        name: "purchase".into(),
        occurred_at: occurred.to_rfc3339(),
        url: None,
        referrer: None,
        properties: Default::default(),
        business_key: business.map(str::to_owned),
        pageview_id: None,
        engaged_ms: None,
    }
}
pub(super) fn input(
    events: &[Event],
    source: SourceClass,
    context: IngestContext,
    body: Instant,
) -> WriteInput {
    let tenant = tenant(source);
    let candidates = events
        .iter()
        .enumerate()
        .map(|(index, event)| {
            Candidate::prepare(
                index as u16,
                event,
                &tenant,
                &context,
                &ring(context.current_kid),
                None,
            )
        })
        .collect();
    WriteInput {
        body_completed: body,
        tenant,
        context: Arc::new(context),
        visitor_input: VisitorInput::new(None, None, ua()),
        candidates,
        diagnostic: false,
    }
}
pub(super) fn journal() -> FakeJournal {
    FakeJournal::new(FakeClocks::new(instant(), Instant::now()))
}
pub(super) fn request(events: &[Event], writer: &FakeJournal) -> WriteInput {
    input(
        events,
        SourceClass::TrustedServer,
        context(),
        writer.clocks.monotonic(),
    )
}
pub(super) fn outcome(output: WriteOutput) -> EventOutcome {
    output.events[0].outcome.clone()
}
pub(super) fn accepted(result: &EventOutcome) -> bool {
    matches!(result, EventOutcome::Accepted { .. })
}
pub(super) fn duplicate(result: &EventOutcome) -> bool {
    matches!(result, EventOutcome::Duplicate { .. })
}
pub(super) fn rejection(result: &EventOutcome, code: &str) -> bool {
    matches!(result, EventOutcome::Rejected(rejection) if rejection.code == code)
}

pub(super) async fn write_with(
    writer: &FakeJournal,
    events: &[Event],
    source: SourceClass,
    context: IngestContext,
) -> WriteOutput {
    writer
        .write(input(events, source, context, writer.clocks.monotonic()))
        .await
        .expect("write")
}

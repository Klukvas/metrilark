//! 503 `Retry-After` follows the class of the cause (ADR-0002 §10, 2-25):
//! 1 s without jitter, 5 s and 15 s with server jitter of ±20 %.
use super::{super::*, support::*};
use crate::journal::{Coverage, EnvKind, Persistence, Step6Witness, WriteError, WriteOutput};
use crate::{
    SourceClass,
    journal::fake::Fault,
    retry::{FixedJitter, RetryClass, RetryJitter, SystemJitter},
};
use UnavailableReason::*;

// Independent of `UnavailableReason::class`: one list per row of the final table of
// ADR-0002 §10 (2-25), in the table's own order. A new reason must be placed here
// by a reviewer who has read the row; the test below fails until it is.

/// Row 1 s: `lock_timeout` inside `journal.lock_keys` (event_id / business_key) and
/// the LSN barrier over 2 s. "Других причин у класса нет."
const RACE: [UnavailableReason; 3] = [EventIdRace, BusinessKeyRace, LsnBarrier];
/// Row 5 s ± 20 %: overload (global ceiling, load-shed/concurrency/tower, in-flight
/// body budget), journal (crash recovery, no primary, replica wait, pool, BEGIN/ACK
/// deadlines, unknown COMMIT, role timeouts, `lock_timeout` outside lock_keys),
/// stores and control plane (salt, dedup keys, backend-key TTL, no plan cache,
/// stale-if-error id/plan, cache miss timeout/error, timezone snapshot, diagnostic
/// lookup/reserve, failed-lookup limits of tokens and public ids), no step-6 grant before 2-03 and a writer
/// input invariant violation (`AdmissionGrantMissing`, `InvalidWriteInput`).
const TRANSIENT: [UnavailableReason; 28] = [
    GlobalCeiling,
    LoadShed,
    BodyBudget,
    AdmissionGrantMissing,
    CrashRecovery,
    NoPrimary,
    ReplicaWait,
    PoolExhausted,
    BeginDeadline,
    AckDeadline,
    CommitUnknown,
    RoleTimeout,
    DdlLockTimeout,
    SaltStore,
    DedupKeyStore,
    SessionInvariant,
    BackendKeyTtlExpired,
    PlanCacheMissing,
    StaleIfErrorPublicId,
    StaleIfErrorPlan,
    CacheMissTimeout,
    CacheMissError,
    ProjectSnapshot,
    DiagnosticLookup,
    DiagnosticReserve,
    FailedLookupLimit,
    PublicIdLookupLimit,
    InvalidWriteInput,
];
/// Row 15 s ± 20 %: budgets (full journal, org share, side pool, org share of it,
/// key budget, volume < 2 GiB, snapshot > 30 s, no snapshot yet, no snapshot until
/// seeding, horizon > 60 s / > 180 s), long closed states (admission CLOSED,
/// INCOMPLETE restore, any ADR-0001 §4а case), missing partition, missing plan
/// version with a loaded cache, internally contradictory CP snapshot; registry
/// reconcile temporarily 15 (open, 4-07).
const CAPACITY: [UnavailableReason; 23] = [
    JournalFull,
    OrganizationJournalShare,
    SideStagingPool,
    OrganizationSideShare,
    KeyBudget,
    VolumeLow,
    BudgetSnapshotStale,
    BudgetSnapshotMissing,
    SeedPending,
    HorizonStalledQuotaStop,
    HorizonStalledAll,
    AdmissionClosed,
    RestoreIncomplete,
    SeqRangeExhausted,
    ClonedSlotId,
    UnknownLineage,
    StandbyAhead,
    ReceiptMismatch,
    AuthorityInconsistent,
    PartitionMissing,
    PlanVersionMissing,
    CpSnapshotInconsistent,
    RegistryReconcile,
];

/// Fails every write with the scripted cause.
struct Failing(UnavailableReason);
impl JournalWriter for Failing {
    async fn write(&self, _: WriteInput) -> Result<WriteOutput, WriteError> {
        Err(WriteError::unavailable(self.0, Persistence::NotWritten))
    }
}
fn router(reason: UnavailableReason, jitter: impl RetryJitter + 'static) -> axum::Router {
    let control = Arc::new(fake::FakeControlPlane::new(
        now(),
        Lookup::Resolved(resolved(SourceClass::TrustedServer)),
    ));
    let config = HttpConfig {
        retry_jitter: Arc::new(jitter),
        ..HttpConfig::default()
    };
    ingest_router_with_config(Arc::new(Failing(reason)), control, ring(), config).expect("router")
}
async fn retry_after(router: &axum::Router) -> String {
    let (status, headers, body) = call(
        router,
        request(SourceClass::TrustedServer, event().to_string()),
    )
    .await;
    assert_eq!(status, 503);
    assert_eq!(body["code"], "temporarily_unavailable");
    headers["retry-after"].to_str().expect("header").to_owned()
}

#[test]
fn every_reason_belongs_to_exactly_one_adr_class() {
    let mut listed: Vec<_> = [RACE.as_slice(), &TRANSIENT, &CAPACITY].concat();
    assert_eq!(listed.len(), UnavailableReason::ALL.len());
    for reason in UnavailableReason::ALL {
        let position = listed.iter().position(|item| *item == reason);
        assert!(position.is_some(), "{reason:?} is missing from the table");
        listed.swap_remove(position.expect("checked"));
    }
    assert!(listed.is_empty());
    for (class, reasons) in [
        (RetryClass::Race, RACE.as_slice()),
        (RetryClass::Transient, &TRANSIENT),
        (RetryClass::Capacity, &CAPACITY),
    ] {
        for reason in reasons {
            assert_eq!(reason.class(), class, "{reason:?}");
            // The error stores only the cause; its class cannot diverge from it.
            let error = WriteError::unavailable(*reason, Persistence::NotWritten);
            assert_eq!(error.retry_class(), Some(class), "{reason:?}");
        }
    }
}

#[tokio::test]
async fn each_reason_sends_its_class_value_at_every_jitter_position() {
    for (class, reasons, [lowest, center, highest]) in [
        (RetryClass::Race, RACE.as_slice(), ["1", "1", "1"]),
        (RetryClass::Transient, TRANSIENT.as_slice(), ["4", "5", "6"]),
        (
            RetryClass::Capacity,
            CAPACITY.as_slice(),
            ["12", "15", "18"],
        ),
    ] {
        for reason in reasons {
            assert_eq!(reason.class(), class);
            for (jitter, expected) in [
                (FixedJitter::Lowest, lowest),
                (FixedJitter::Center, center),
                (FixedJitter::Highest, highest),
            ] {
                let actual = retry_after(&router(*reason, jitter)).await;
                assert_eq!(actual, expected, "{reason:?} {jitter:?}");
            }
        }
    }
}

#[tokio::test]
async fn random_jitter_stays_inside_the_class_range_and_is_chosen_by_the_server() {
    for reason in UnavailableReason::ALL {
        let (low, high) = reason.class().bounds();
        let app = router(reason, SystemJitter);
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..60 {
            let value: u16 = retry_after(&app).await.parse().expect("integer seconds");
            assert!((low..=high).contains(&value), "{reason:?}: {value}");
            seen.insert(value);
        }
        if low == high {
            assert_eq!(seen.len(), 1, "{reason:?} must not be jittered");
        }
    }
}

#[tokio::test]
async fn client_supplied_retry_hints_do_not_influence_the_server_value() {
    let app = router(JournalFull, FixedJitter::Lowest);
    let mut req = request(SourceClass::TrustedServer, event().to_string());
    req.headers_mut()
        .insert("retry-after", "299".parse().expect("header"));
    req.headers_mut()
        .insert("x-retry-jitter", "7".parse().expect("header"));
    let (status, headers, _) = call(&app, req).await;
    assert_eq!(
        (status, headers["retry-after"].to_str().expect("header")),
        (503, "12")
    );
}

#[tokio::test]
async fn real_journal_faults_map_through_their_class() {
    // (fault, expected Retry-After with the highest jitter: classes 1/5 show it).
    for (fault, expected) in [
        (
            Fault {
                lock_timeout: true,
                ..Fault::default()
            },
            "1",
        ),
        (
            Fault {
                begin_timeout: true,
                ..Fault::default()
            },
            "6",
        ),
        (
            Fault {
                ack_timeout: true,
                ..Fault::default()
            },
            "6",
        ),
        (
            Fault {
                unknown_commit: Some(false),
                ..Fault::default()
            },
            "6",
        ),
    ] {
        let h = Harness::with_jitter(resolved(SourceClass::TrustedServer), FixedJitter::Highest);
        h.writer.journal.fault_next(fault.clone());
        let (status, headers, _) = h.send(event()).await;
        assert_eq!(status, 503, "{fault:?}");
        assert_eq!(headers["retry-after"], expected, "{fault:?}");
    }
    let h = Harness::with_jitter(resolved(SourceClass::TrustedServer), FixedJitter::Highest);
    assert_eq!(h.send(event()).await.0, 202);
    h.writer.journal.fault_next(Fault {
        replica_barrier: true,
        ..Fault::default()
    });
    let (status, headers, _) = h.send(event()).await; // duplicate: no-insert LSN barrier
    assert_eq!(
        (status, headers["retry-after"].to_str().expect("header")),
        (503, "1")
    );
}

#[tokio::test]
async fn http_layer_503_causes_use_the_same_classes() {
    for (lookup, expected) in [(Lookup::Unavailable, ["4", "5", "6"])] {
        for (jitter, value) in [
            (FixedJitter::Lowest, expected[0]),
            (FixedJitter::Center, expected[1]),
            (FixedJitter::Highest, expected[2]),
        ] {
            let h = Harness::with_jitter(resolved(SourceClass::TrustedServer), jitter);
            h.control.set_lookup(lookup.clone());
            let (status, headers, _) = h.send(event()).await;
            assert_eq!(status, 503);
            assert_eq!(headers["retry-after"], value);
            assert_eq!(h.writer.calls(), 0);
        }
    }
    // No admission grant (2-03 seam) is an overload-class refusal, 5 s ± 20 %.
    let h = Harness::with_jitter(
        Resolved {
            admission: None,
            ..resolved(SourceClass::TrustedServer)
        },
        FixedJitter::Highest,
    );
    let (status, headers, _) = h.send(event()).await;
    assert_eq!(
        (status, headers["retry-after"].to_str().expect("header")),
        (503, "6")
    );
}

#[tokio::test]
async fn refusals_keep_their_fixed_values_and_are_not_jittered() {
    for jitter in [FixedJitter::Lowest, FixedJitter::Highest] {
        let mut scope = resolved(SourceClass::TrustedServer);
        scope.ingest_paused_at = Some(now());
        let h = Harness::with_jitter(scope, jitter);
        let (status, headers, _) = h.send(event()).await;
        assert_eq!(
            (status, headers["retry-after"].to_str().expect("header")),
            (429, "300")
        );
    }
}

fn with_context(change: impl FnOnce(&mut IngestContext)) -> Resolved {
    let mut scope = resolved(SourceClass::TrustedServer);
    let mut context = (*scope.context).clone();
    change(&mut context);
    scope.context = Arc::new(context);
    scope
}

#[tokio::test]
async fn stale_or_missing_budget_snapshot_through_the_writer_is_15_seconds_plus_minus_20_percent() {
    for coverage in [
        // Ended exactly at primary now: stale.
        Coverage {
            from: now() - chrono::Duration::seconds(60),
            until: now(),
        },
        // Not published yet: initial state.
        Coverage {
            from: now() + chrono::Duration::seconds(1),
            until: now() + chrono::Duration::seconds(31),
        },
    ] {
        for (jitter, expected) in [(FixedJitter::Lowest, "12"), (FixedJitter::Highest, "18")] {
            let scope = with_context(|context| context.budgets.coverage = coverage.clone());
            let h = Harness::with_jitter(scope, jitter);
            let (status, headers, body) = h.send(event()).await;
            assert_eq!(status, 503);
            assert_eq!(body["code"], "temporarily_unavailable");
            assert_eq!(headers["retry-after"], expected);
            assert_eq!(h.writer.calls(), 1);
            assert!(h.writer.journal.snapshot().records.is_empty());
        }
    }
}

#[tokio::test]
async fn missing_admission_grant_has_one_class_in_http_and_writer() {
    // HTTP: no RequestAdmission. Writer: no Step6Witness. Both are AdmissionGrantMissing.
    let http = Resolved {
        admission: None,
        ..resolved(SourceClass::TrustedServer)
    };
    let writer = with_context(|context| context.step6 = None);
    let too_small = with_context(|context| {
        context.step6 = Some(Step6Witness::Admitted { max_new_events: 0 });
    });
    for jitter in [FixedJitter::Lowest, FixedJitter::Highest] {
        let mut values = Vec::new();
        for (scope, writer_calls) in [
            (http.clone(), 0),
            (writer.clone(), 1),
            (too_small.clone(), 1),
        ] {
            let h = Harness::with_jitter(scope, jitter);
            let (status, headers, _) = h.send(event()).await;
            assert_eq!(status, 503);
            assert_eq!(h.writer.calls(), writer_calls);
            values.push(headers["retry-after"].to_str().expect("header").to_owned());
        }
        let expected = if jitter == FixedJitter::Lowest {
            "4"
        } else {
            "6"
        };
        assert_eq!(values, [expected; 3]);
    }
    assert_eq!(
        UnavailableReason::AdmissionGrantMissing.class(),
        RetryClass::Transient
    );
}

#[tokio::test]
async fn stale_budgets_together_with_uncovered_cp_evidence_stay_15_seconds() {
    for (jitter, expected) in [(FixedJitter::Lowest, "12"), (FixedJitter::Highest, "18")] {
        let scope = with_context(|context| {
            context.coverage = Coverage {
                from: now() - chrono::Duration::days(2),
                until: now(),
            };
            context.budgets.coverage = Coverage {
                from: now() - chrono::Duration::seconds(60),
                until: now(),
            };
        });
        let h = Harness::with_jitter(scope, jitter);
        let (status, headers, _) = h.send(event()).await;
        assert_eq!(status, 503);
        assert_eq!(headers["retry-after"], expected);
        assert!(h.writer.journal.snapshot().records.is_empty());
    }
}

#[tokio::test]
async fn control_plane_failures_are_5_seconds_and_an_inconsistent_plan_is_15() {
    // Unavailable primary (cache miss with an error), 5 s class.
    let h = Harness::with_jitter(resolved(SourceClass::TrustedServer), FixedJitter::Highest);
    h.control.set_lookup(Lookup::Unavailable);
    assert_eq!(h.send(event()).await.1["retry-after"], "6");
    // Trial/past-due without a stop point: a contradictory entitlement snapshot,
    // a consistency error cleared by an operator: 15 s class.
    let mut scope = resolved(SourceClass::TrustedServer);
    scope.plan.state = EntitlementState::PastDue;
    scope.plan.ingest_stops_at = None;
    for (jitter, expected) in [(FixedJitter::Lowest, "12"), (FixedJitter::Highest, "18")] {
        let h = Harness::with_jitter(scope.clone(), jitter);
        let (status, headers, _) = h.send(event()).await;
        assert_eq!(
            (status, headers["retry-after"].to_str().expect("header")),
            (503, expected)
        );
        assert_eq!(h.writer.calls(), 0);
    }
}

/// Control plane scripted per call kind; `Hang` never answers (500 ms timeout).
#[derive(Clone)]
enum Answer {
    Hang,
    Error,
    Stale(Box<Resolved>),
}
struct Scripted {
    lookup: Answer,
    refresh: Answer,
}
impl Scripted {
    async fn answer(answer: &Answer) -> Lookup {
        match answer {
            Answer::Hang => std::future::pending().await,
            Answer::Error => Lookup::Unavailable,
            Answer::Stale(resolved) => Lookup::Resolved((**resolved).clone()),
        }
    }
}
impl ControlPlane for Scripted {
    async fn lookup(&self, _: &Credential) -> Lookup {
        Self::answer(&self.lookup).await
    }
    async fn refresh(&self, _: &Credential) -> Lookup {
        Self::answer(&self.refresh).await
    }
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        now()
    }
}

/// A record `age` seconds old by both clocks, optionally marked stale.
fn aged(source: SourceClass, age: u64, stale_until: Option<i64>) -> Answer {
    Answer::Stale(Box::new(Resolved {
        fetched_at: tokio::time::Instant::now() - std::time::Duration::from_secs(age),
        fetched_at_utc: now() - chrono::Duration::seconds(age as i64),
        stale_until: stale_until.map(|until| now() + chrono::Duration::seconds(until)),
        ..resolved(source)
    }))
}

/// The reason is observable here only; the client response carries no cause.
/// After the body a public identifier goes through `lookup` (stale-if-error
/// applies), a backend key through `refresh`; the causes are those of the phase.
#[tokio::test(start_paused = true)]
async fn lookup_failures_keep_their_cause_by_channel_phase_and_kind() {
    for (channel, source, ttl_or_stale) in [
        (
            KeyChannel::Public,
            SourceClass::PublicBrowser,
            StaleIfErrorPublicId,
        ),
        (
            KeyChannel::Backend,
            SourceClass::TrustedServer,
            BackendKeyTtlExpired,
        ),
    ] {
        let credential = Credential::new(channel, EnvKind::Production, "unused".to_owned().into());
        // Past the TTL without a stale mark, and past the 360 s stale window.
        let expired = aged(source, 61, None);
        let window_over = aged(source, 361, Some(-1));
        for (after_body, kind, expected) in [
            // Before the body: a miss ends in a timeout or an error; an old snapshot
            // is the expired TTL / exhausted stale-if-error window of its channel.
            (false, Answer::Hang, CacheMissTimeout),
            (false, Answer::Error, CacheMissError),
            (false, expired.clone(), ttl_or_stale),
            (false, window_over.clone(), ttl_or_stale),
            // After the body every failure is an expired TTL / stale window of
            // the channel, never a plain miss.
            (true, Answer::Hang, ttl_or_stale),
            (true, Answer::Error, ttl_or_stale),
            (true, expired.clone(), ttl_or_stale),
            (true, window_over.clone(), ttl_or_stale),
        ] {
            let control = Scripted {
                lookup: kind.clone(),
                refresh: kind,
            };
            let error = lookup(&control, &credential, after_body)
                .await
                .expect_err("503");
            assert_eq!(
                error.unavailable_reason(),
                Some(expected),
                "{channel:?} after_body={after_body}"
            );
            let response = error.render(&FixedJitter::Center);
            assert_eq!(response.status(), 503);
            assert_eq!(response.headers()["retry-after"], "5");
        }
    }
}

/// `stale_until` keeps a public record valid for up to 360 s from its send in
/// both phases; on a backend record it is never valid, even when young.
#[tokio::test(start_paused = true)]
async fn a_stale_mark_serves_public_records_only() {
    let public = Credential::new(
        KeyChannel::Public,
        EnvKind::Production,
        "unused".to_owned().into(),
    );
    let backend = Credential::new(
        KeyChannel::Backend,
        EnvKind::Production,
        "unused".to_owned().into(),
    );
    for after_body in [false, true] {
        let stale = aged(SourceClass::PublicBrowser, 100, Some(260));
        let control = Scripted {
            lookup: stale.clone(),
            refresh: Answer::Error,
        };
        let served = lookup(&control, &public, after_body).await.expect("stale");
        assert_eq!(
            served.valid_until(now()),
            Some(now() + chrono::Duration::seconds(260)),
            "after_body={after_body}"
        );
        for record in [
            aged(SourceClass::TrustedServer, 0, Some(300)),
            aged(SourceClass::TrustedServer, 100, Some(260)),
        ] {
            let control = Scripted {
                lookup: record.clone(),
                refresh: record,
            };
            let error = lookup(&control, &backend, after_body)
                .await
                .expect_err("503");
            assert_eq!(error.unavailable_reason(), Some(BackendKeyTtlExpired));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn validity_never_passes_not_after() {
    let bound = now() + chrono::Duration::seconds(10);
    let fresh = Resolved {
        not_after: Some(bound),
        ..resolved(SourceClass::TrustedServer)
    };
    assert_eq!(fresh.valid_until(now()), Some(bound));
    assert_eq!(fresh.valid_until(bound), None);
    let Answer::Stale(stale) = aged(SourceClass::PublicBrowser, 100, Some(260)) else {
        unreachable!("aged answers with a record");
    };
    let stale = Resolved {
        not_after: Some(bound),
        ..*stale
    };
    assert_eq!(stale.valid_until(now()), Some(bound));
}

type SnapshotCase = (&'static str, fn(&mut IngestContext), [&'static str; 2]);

/// Which writer-side snapshot problems are 15 s (consistency errors) and which
/// stay 5 s (coverage race against `received_at`). Exact values at both jitter ends.
#[tokio::test]
async fn contradictory_snapshots_are_15_seconds_and_the_coverage_race_stays_5() {
    let cases: [SnapshotCase; 5] = [
        (
            "floor date without day start",
            |context| {
                context.timezone.floor_date = Some("2026-11-10".parse().expect("date"));
            },
            ["12", "18"],
        ),
        (
            "floor day start without date",
            |context| {
                context.timezone.floor_day_start = Some(now() - chrono::Duration::days(1));
            },
            ["12", "18"],
        ),
        (
            "plan cache loaded without a version at accepted_at",
            |context| {
                context.tariff_versions.clear();
            },
            ["12", "18"],
        ),
        (
            "zone not yet effective at received_at (coverage race)",
            |context| {
                context.timezone.effective_at = Some(now() + chrono::Duration::seconds(5));
            },
            ["4", "6"],
        ),
        (
            "snapshot window does not cover received_at",
            |context| {
                context.coverage = Coverage {
                    from: now() - chrono::Duration::days(2),
                    until: now(),
                };
            },
            ["4", "6"],
        ),
    ];
    for (name, change, [lowest, highest]) in cases {
        for (jitter, expected) in [
            (FixedJitter::Lowest, lowest),
            (FixedJitter::Highest, highest),
        ] {
            let h = Harness::with_jitter(with_context(change), jitter);
            let (status, headers, _) = h.send(event()).await;
            assert_eq!(status, 503, "{name}");
            assert_eq!(headers["retry-after"], expected, "{name} {jitter:?}");
            assert!(h.writer.journal.snapshot().records.is_empty(), "{name}");
        }
    }
}
/// The lookup of one request, through a fresh failed-search gate.
async fn lookup<C: ControlPlane>(
    control: &C,
    credential: &Credential,
    after_body: bool,
) -> Result<Resolved, super::super::HttpError> {
    let gate = crate::admission::PublicIdGate::new(
        std::sync::Arc::new(crate::admission::RateLimits::default()),
        None,
        None,
    );
    super::super::resolve(control, credential, after_body, &gate).await
}

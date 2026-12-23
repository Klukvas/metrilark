//! The real overlay and HTTP/writer seams, without database I/O.
use super::super::{budget::Observed, verdict::overlay};
use super::fakes::open_budget;
use crate::SourceClass;
use crate::http::tests::support::{self, Harness, event};
use crate::http::{EntitlementState, RequestAdmission, Resolved};
use crate::journal::{EnvKind, Step6Witness, UnavailableReason};
use crate::journal_pg::{BudgetSnapshot, LocalDelta, QuotaCell, QuotaCount};
use metrilark_metering::QuotaLimits;
use std::sync::Arc;

pub(super) fn record(source: SourceClass, staging: bool) -> Resolved {
    let mut record = support::resolved(source);
    record.tenant.env_kind = if staging {
        EnvKind::Staging
    } else {
        EnvKind::Production
    };
    record.plan.quota = Some(Arc::new(crate::http::control::WindowQuota {
        start: support::now() - chrono::Duration::hours(1),
        end: support::now() + chrono::Duration::hours(1),
        limits: QuotaLimits {
            included_events: 100_000,
            stop_point_pct: 120,
            trusted_stop_pct: Some(150),
            tolerance: 20_000,
            staging_limit: 10_000,
            window_credit: 0,
            trial: false,
        },
    }));
    record
}

/// Window start of [`record`]: what the sampler stamps on its rows while
/// the plan cache and the sampler agree.
fn window_start() -> chrono::DateTime<chrono::Utc> {
    support::now() - chrono::Duration::hours(1)
}

/// A cell published for the record's own window.
fn counted(count: i64) -> QuotaCount {
    QuotaCount {
        window_start: window_start(),
        count,
    }
}

pub(super) fn snapshot(record: &Resolved, count: i64) -> BudgetSnapshot {
    published(record, window_start(), count)
}

/// The twelve cells of one organization as the sampler published them for
/// `window`: the production billable cell carries `count`, the rest are zero.
fn published(
    record: &Resolved,
    window: chrono::DateTime<chrono::Utc>,
    count: i64,
) -> BudgetSnapshot {
    let mut snapshot = open_budget();
    for env_kind in [1, 2] {
        for source_class in [1, 2] {
            for bill_class in [1, 2, 3] {
                snapshot.quota.insert(
                    QuotaCell {
                        organization_id: record.tenant.organization_id,
                        env_kind,
                        source_class,
                        bill_class,
                    },
                    QuotaCount {
                        window_start: window,
                        count: if env_kind == 1 && source_class == 1 && bill_class == 1 {
                            count
                        } else {
                            0
                        },
                    },
                );
            }
        }
    }
    snapshot
}

mod refresh;

fn serve(record: Resolved, snapshot: BudgetSnapshot, delta: &LocalDelta) -> Resolved {
    overlay(
        record,
        &Observed::Fresh {
            snapshot: Arc::new(snapshot),
            age_ms: 0,
        },
        support::now(),
        delta,
        None,
    )
}

fn stopped(record: &Resolved) -> bool {
    match &record.context.step6 {
        Some(Step6Witness::Refused { .. }) => true,
        Some(Step6Witness::Quota { check, .. }) => check.stopped().unwrap(),
        _ => false,
    }
}

#[test]
fn paid_shared_total_uses_distinct_trusted_point_and_signed_cells() {
    for source in [SourceClass::PublicBrowser, SourceClass::TrustedServer] {
        let record = record(source, false);
        let mut snapshot = snapshot(&record, 119_999);
        let trusted = snapshot
            .quota
            .get_mut(&QuotaCell {
                organization_id: record.tenant.organization_id,
                env_kind: 1,
                source_class: 2,
                bill_class: 1,
            })
            .expect("cell");
        *trusted = counted(1);
        let result = serve(record.clone(), snapshot.clone(), &LocalDelta::default());
        assert_eq!(stopped(&result), source == SourceClass::PublicBrowser);
        *snapshot
            .quota
            .get_mut(&QuotaCell {
                organization_id: record.tenant.organization_id,
                env_kind: 1,
                source_class: 2,
                bill_class: 1,
            })
            .expect("cell") = counted(-1);
        assert!(!stopped(&serve(record, snapshot, &LocalDelta::default())));
    }
}

#[test]
fn trusted_null_falls_back_trial_is_one_hundred_and_credits_extend_production_only() {
    for (trial, trusted_pct, credit, expected_stop) in [
        (false, None, 0, 120_000),
        (true, Some(150), 0, 100_000),
        (false, Some(150), 7, 150_007),
    ] {
        let mut record = record(SourceClass::TrustedServer, false);
        let limits = &mut Arc::make_mut(record.plan.quota.as_mut().expect("limits")).limits;
        limits.trial = trial;
        limits.trusted_stop_pct = trusted_pct;
        limits.window_credit = credit;
        for count in [expected_stop - 1, expected_stop] {
            let result = serve(
                record.clone(),
                snapshot(&record, count),
                &LocalDelta::default(),
            );
            assert_eq!(stopped(&result), count == expected_stop);
            assert!(
                matches!(result.admission, Some(RequestAdmission::Admitted { .. })),
                "trusted quota stops only step6"
            );
        }
    }
}

#[test]
fn staging_sums_both_sources_and_bots_but_not_diagnostic_or_production() {
    for source in [SourceClass::PublicBrowser, SourceClass::TrustedServer] {
        for total in [9_999, 10_000] {
            let record = record(source, true);
            let mut snapshot = snapshot(&record, i64::MAX);
            for (source_class, bill_class, count) in [
                (1, 1, 3_000),
                (1, 2, 3_000),
                (2, 1, 3_000),
                (2, 2, total - 9_000),
                (1, 3, i64::MAX),
                (2, 3, i64::MAX),
            ] {
                snapshot.quota.insert(
                    QuotaCell {
                        organization_id: record.tenant.organization_id,
                        env_kind: 2,
                        source_class,
                        bill_class,
                    },
                    counted(count),
                );
            }
            let result = serve(record, snapshot, &LocalDelta::default());
            assert_eq!(stopped(&result), total == 10_000);
            assert!(
                matches!(result.admission, Some(RequestAdmission::Admitted { .. })),
                "lookup does not freeze a quota decision before the class step"
            );
        }
    }
}

#[test]
fn local_commits_stop_before_the_next_sampler_cycle_and_missing_evidence_closes() {
    let record = record(SourceClass::PublicBrowser, false);
    let snapshot = snapshot(&record, 119_999);
    let delta = LocalDelta::default();
    delta.record(
        1,
        7,
        &[QuotaCell {
            organization_id: record.tenant.organization_id,
            env_kind: 1,
            source_class: 2,
            bill_class: 1,
        }],
        support::now(),
    );
    assert!(stopped(&serve(record.clone(), snapshot.clone(), &delta)));
    for mode in 0..3 {
        let mut snapshot = snapshot.clone();
        match mode {
            0 => {
                snapshot.quota.remove(&QuotaCell {
                    organization_id: record.tenant.organization_id,
                    env_kind: 1,
                    source_class: 2,
                    bill_class: 1,
                });
            }
            1 => snapshot.counted = None,
            _ => snapshot.quota_epoch_ready = false,
        }
        let result = serve(record.clone(), snapshot, &LocalDelta::default());
        assert_eq!(
            result.budget_refusal,
            Some(if mode == 2 {
                UnavailableReason::SeedPending
            } else {
                UnavailableReason::BudgetSnapshotMissing
            })
        );
    }
}

/// 2-38: the sampler's CP window read (a minute, up to five on a failing CP)
/// and admission's plan cache refresh independently, so right after a window
/// change the published rows still carry the window before it. The published
/// sum is far beyond every stop point below: with the window in the row,
/// admission may compare it with the limits of its own window only.
const OLD_WINDOW_SUM: i64 = 1_000_000;
/// November, the window the refreshed plan cache already has.
const MONTH: &str = "2026-11-01T00:00:00Z";
const NEXT_MONTH: &str = "2026-12-01T00:00:00Z";

/// The verdict for a public browser whose rows were published for
/// `published_for` while its plan is on November with `included_events`
/// (stop point 120 %), after `own` of its own commits inside November.
fn after_window_change(published_for: &str, included_events: i64, own: i64) -> Resolved {
    let mut record = record(SourceClass::PublicBrowser, false);
    let quota = Arc::make_mut(record.plan.quota.as_mut().expect("window"));
    quota.start = MONTH.parse().expect("window start");
    quota.end = NEXT_MONTH.parse().expect("window end");
    quota.limits.included_events = included_events;
    let window = published_for.parse().expect("published window");
    let snapshot = published(&record, window, OLD_WINDOW_SUM);
    let delta = LocalDelta::default();
    let cell = QuotaCell {
        organization_id: record.tenant.organization_id,
        env_kind: 1,
        source_class: 1,
        bill_class: 1,
    };
    // One transaction per commit: a repeated txid is a producer contract
    // break, not an accepted event.
    for txid in 1..=own {
        delta.record(
            1,
            u64::try_from(txid).expect("txid"),
            &[cell],
            support::now(),
        );
    }
    serve(record, snapshot, &delta)
}

/// No early stop and no unknown count on the old rows, and no undercount
/// either: with a stop point of twelve events only the organization's own
/// commits inside the new window reach it.
fn only_the_current_window_counts(published_for: &str) {
    let open = after_window_change(published_for, 100_000, 0);
    assert_eq!(
        open.budget_refusal, None,
        "a row of another window is not an unknown count"
    );
    assert!(
        !stopped(&open),
        "a sum of the window before the change cannot stop the new one"
    );
    for own in [11, 12] {
        let result = after_window_change(published_for, 10, own);
        assert_eq!(result.budget_refusal, None);
        assert_eq!(
            stopped(&result),
            own == 12,
            "own commits inside the new window are counted in full"
        );
    }
}

#[test]
fn a_new_month_compares_only_the_rows_of_the_new_month() {
    // The sampler's cache still holds October; an October sum cannot meet
    // November's limits.
    only_the_current_window_counts("2026-10-01T00:00:00Z");
}

#[test]
fn trial_to_paid_compares_only_the_rows_of_the_paid_window() {
    // The trial window overlaps the paid one, so the publication lands inside
    // both and only the start tells the two counts apart.
    only_the_current_window_counts("2026-10-20T13:00:00Z");
}

#[test]
fn a_smaller_tariff_inside_one_window_still_stops_on_the_published_sum() {
    // A tariff change alone does not move the window: the published sum is
    // this window's own and must meet the smaller stop point at once.
    let mut record = record(SourceClass::PublicBrowser, false);
    let quota = Arc::make_mut(record.plan.quota.as_mut().expect("window"));
    quota.limits.included_events = 10;
    let snapshot = snapshot(&record, OLD_WINDOW_SUM);
    let result = serve(record, snapshot, &LocalDelta::default());
    assert_eq!(result.budget_refusal, None);
    assert!(
        stopped(&result),
        "the window did not change: the sum stands"
    );
}

#[test]
fn internal_has_no_window_limit_and_horizon_checks_remaining_strictly() {
    let mut record = record(SourceClass::PublicBrowser, false);
    let mut snapshot = snapshot(&record, 100_001);
    snapshot.global.horizon_lag_ms = 60_001;
    assert_eq!(
        serve(record.clone(), snapshot.clone(), &LocalDelta::default()).budget_refusal,
        Some(UnavailableReason::HorizonStalledQuotaStop)
    );
    record.plan.state = EntitlementState::Internal;
    record.plan.quota = None;
    snapshot.quota.clear();
    snapshot.counted = None;
    assert!(matches!(
        serve(record, snapshot, &LocalDelta::default()).admission,
        Some(RequestAdmission::Admitted { .. })
    ));
}

#[tokio::test]
async fn public_quota_refusal_has_scope_retry_and_no_usage_or_writer_call() {
    let record = record(SourceClass::PublicBrowser, false);
    let resolved = serve(
        record.clone(),
        snapshot(&record, 120_000),
        &LocalDelta::default(),
    );
    let harness = Harness::with(resolved);
    let (status, headers, body) = harness.send(event()).await;
    assert_eq!(status, 429);
    assert_eq!(headers["retry-after"], "300");
    assert_eq!(body["scope"], "organization");
    assert_eq!(body["code"], "quota_exceeded");
    assert_eq!(body.as_object().expect("object").len(), 3);
    assert_eq!(harness.writer.calls(), 0);
}

#[tokio::test]
async fn trusted_duplicate_survives_the_stop_but_any_new_event_refuses_the_entire_batch() {
    let record = record(SourceClass::TrustedServer, false);
    let harness = Harness::with(serve(
        record.clone(),
        snapshot(&record, 0),
        &LocalDelta::default(),
    ));
    assert_eq!(harness.send(event()).await.0, 202);
    harness.update(serve(
        record.clone(),
        snapshot(&record, 150_000),
        &LocalDelta::default(),
    ));
    let (status, _, body) = harness.send(event()).await;
    assert_eq!(status, 202);
    assert_eq!(body["results"][0]["status"], "duplicate");
    let mut new = event();
    new["event_id"] = serde_json::json!("0192c9a4-1000-7000-8000-000000000002");
    let (status, headers, body) = harness
        .send(serde_json::json!({"events":[event(),new]}))
        .await;
    assert_eq!(status, 429);
    assert_eq!(headers["retry-after"], "300");
    assert_eq!(body["scope"], "organization");
}

#[tokio::test]
async fn unknown_seed_and_stalled_horizon_reach_http_as_503_without_usage() {
    for cause in [
        UnavailableReason::BudgetSnapshotMissing,
        UnavailableReason::SeedPending,
        UnavailableReason::HorizonStalledQuotaStop,
    ] {
        let record = record(SourceClass::PublicBrowser, false);
        let mut snapshot = snapshot(&record, 100_001);
        match cause {
            UnavailableReason::SeedPending => snapshot.quota_epoch_ready = false,
            UnavailableReason::HorizonStalledQuotaStop => snapshot.global.horizon_lag_ms = 60_001,
            _ => snapshot.counted = None,
        }
        let resolved = serve(record, snapshot, &LocalDelta::default());
        assert_eq!(resolved.budget_refusal, Some(cause));
        let harness = Harness::with(resolved);
        let (status, headers, body) = harness.send(event()).await;
        assert_eq!(status, 503);
        assert_eq!(headers["retry-after"], "15");
        assert_eq!(body["code"], "temporarily_unavailable");
        assert_eq!(body.as_object().expect("error").len(), 2);
        assert_eq!(harness.writer.calls(), 0);
    }
}

#[test]
fn old_window_snapshot_and_old_local_rows_do_not_cross_into_new_window() {
    let record = record(SourceClass::PublicBrowser, false);
    let mut snapshot = snapshot(&record, 119_999);
    let delta = LocalDelta::default();
    delta.record(
        1,
        7,
        &[QuotaCell {
            organization_id: record.tenant.organization_id,
            env_kind: 1,
            source_class: 1,
            bill_class: 1,
        }],
        support::now() - chrono::Duration::hours(2),
    );
    assert!(!stopped(&serve(record.clone(), snapshot.clone(), &delta)));
    snapshot.written_at = support::now() - chrono::Duration::hours(2);
    assert_eq!(
        serve(record, snapshot, &LocalDelta::default()).budget_refusal,
        Some(UnavailableReason::BudgetSnapshotMissing)
    );
}

#[tokio::test]
async fn staging_trusted_duplicates_are_202_and_new_events_get_environment_scope() {
    let record = record(SourceClass::TrustedServer, true);
    let harness = Harness::with(serve(
        record.clone(),
        snapshot(&record, 0),
        &LocalDelta::default(),
    ));
    let call = |body: serde_json::Value| {
        let request = axum::http::Request::post(crate::http::EVENTS_PATH)
            .header("content-type", "application/json")
            .header(
                "authorization",
                format!(
                    "Bearer {}",
                    support::BACKEND.replacen("mlk_prod_", "mlk_stg_", 1)
                ),
            )
            .body(axum::body::Body::from(body.to_string()))
            .expect("request");
        support::call(&harness.router, request)
    };
    assert_eq!(call(event()).await.0, 202);
    let mut snapshot = snapshot(&record, 0);
    snapshot.quota.insert(
        QuotaCell {
            organization_id: record.tenant.organization_id,
            env_kind: 2,
            source_class: 1,
            bill_class: 2,
        },
        counted(10_000),
    );
    harness.update(serve(record, snapshot, &LocalDelta::default()));
    let (status, _, body) = call(event()).await;
    assert_eq!(status, 202);
    assert_eq!(body["results"][0]["status"], "duplicate");
    let mut new = event();
    new["event_id"] = serde_json::json!("0192c9a4-1000-7000-8000-000000000003");
    let (status, headers, body) = call(new).await;
    assert_eq!(status, 429);
    assert_eq!(headers["retry-after"], "300");
    assert_eq!(body["scope"], "environment");
}

#[tokio::test(start_paused = true)]
async fn an_unwired_control_core_refuses_quota_instead_of_assuming_an_empty_delta() {
    use super::super::{engine::ControlCore, source::BudgetRead};
    use super::fakes::{LIMITS, Rig};
    use crate::http::{ControlPlane, Lookup};

    let rig = Rig::new();
    let template = record(SourceClass::PublicBrowser, false);
    rig.loader.shape(|record| *record = template.clone());
    rig.budget.set(BudgetRead::snapshot(snapshot(&template, 0)));
    for producer_attached in [false, true] {
        let core = ControlCore::new(
            rig.loader.clone(),
            rig.budget.clone(),
            rig.clock.clone(),
            LIMITS,
        );
        let core = if producer_attached {
            core.with_local_delta(LocalDelta::default())
        } else {
            core
        };
        let Lookup::Resolved(resolved) = core.lookup(&super::public(812)).await else {
            panic!("healthy key and budget should resolve");
        };
        if producer_attached {
            assert_eq!(resolved.budget_refusal, None);
            assert!(matches!(
                resolved.admission,
                Some(RequestAdmission::Admitted { .. })
            ));
        } else {
            assert_eq!(
                resolved.budget_refusal,
                Some(UnavailableReason::BudgetSnapshotMissing)
            );
            assert!(resolved.admission.is_none());
            let harness = Harness::with(resolved);
            let (status, _, body) = harness.send(event()).await;
            assert_eq!(status, 503);
            assert_eq!(body["code"], "temporarily_unavailable");
            assert_eq!(harness.writer.calls(), 0);
        }
    }
}

#[tokio::test]
async fn a_commit_after_lookup_is_rechecked_at_public_step0b_and_trusted_step6() {
    for source in [SourceClass::PublicBrowser, SourceClass::TrustedServer] {
        let record = record(source, false);
        let delta = LocalDelta::default();
        let point = if source == SourceClass::PublicBrowser {
            120_000
        } else {
            150_000
        };
        let resolved = serve(record.clone(), snapshot(&record, point - 1), &delta);
        let harness = Harness::with(resolved);
        if source == SourceClass::TrustedServer {
            assert_eq!(harness.send(event()).await.0, 202);
        }
        delta.record(
            1,
            42,
            &[QuotaCell {
                organization_id: record.tenant.organization_id,
                env_kind: 1,
                source_class: 2,
                bill_class: 1,
            }],
            support::now(),
        );
        if source == SourceClass::TrustedServer {
            assert_eq!(
                harness.send(event()).await.0,
                202,
                "dedup precedes the live check"
            );
        }
        let mut new = event();
        new["event_id"] = serde_json::json!("0192c9a4-1000-7000-8000-000000000009");
        let (status, headers, body) = harness.send(new).await;
        assert_eq!(status, 429);
        assert_eq!(headers["retry-after"], "300");
        assert_eq!(body["scope"], "organization");
        assert_eq!(
            harness.writer.calls(),
            if source == SourceClass::PublicBrowser {
                0
            } else {
                3
            }
        );
    }
}

#[test]
fn crossing_after_public_step0b_is_in_flight_but_trusted_step6_rechecks() {
    use crate::journal::{Candidate, KeyMatches, VisitorInput, WriteInput};
    for source in [SourceClass::PublicBrowser, SourceClass::TrustedServer] {
        let record = record(source, false);
        let point = if source == SourceClass::PublicBrowser {
            120_000
        } else {
            150_000
        };
        let delta = LocalDelta::default();
        let resolved = serve(record.clone(), snapshot(&record, point - 1), &delta);
        assert!(!stopped(&resolved), "public step0b still below quota");
        let event: crate::validation::Event = serde_json::from_value(event()).unwrap();
        let candidate = Candidate::prepare(
            0,
            &event,
            &resolved.tenant,
            &resolved.context,
            &support::ring(),
            None,
        );
        delta.record(
            1,
            42,
            &[QuotaCell {
                organization_id: resolved.tenant.organization_id,
                env_kind: 1,
                source_class: 2,
                bill_class: 1,
            }],
            support::now(),
        );
        let input = WriteInput {
            body_completed: tokio::time::Instant::now(),
            tenant: resolved.tenant,
            context: resolved.context,
            candidates: vec![candidate],
            visitor_input: VisitorInput::new(
                None,
                None,
                crate::ua::ParsedUa {
                    browser_family: None,
                    browser_major: None,
                    os_family: None,
                    os_major: None,
                    device_type: crate::ua::DeviceType::Unknown,
                },
            ),
            diagnostic: false,
        };
        let outcome =
            crate::decision::resolve_batch(&input, support::now(), &KeyMatches::default());
        assert_eq!(
            outcome.is_ok(),
            source == SourceClass::PublicBrowser,
            "{outcome:?}"
        );
    }
}

#[tokio::test]
async fn pause_quota_and_writer_pause_have_identical_complete_responses_for_each_key() {
    use axum::{body::Body, http::Request};
    for source in [SourceClass::PublicBrowser, SourceClass::TrustedServer] {
        for staging in [false, true] {
            let record = record(source, staging);
            let mut full = snapshot(&record, 150_000);
            if staging {
                full.quota.insert(
                    QuotaCell {
                        organization_id: record.tenant.organization_id,
                        env_kind: 2,
                        source_class: 2,
                        bill_class: 2,
                    },
                    counted(10_000),
                );
            }
            let quota = serve(record.clone(), full, &LocalDelta::default());
            let mut paused = serve(record.clone(), snapshot(&record, 0), &LocalDelta::default());
            paused.ingest_paused_at = Some(support::now());
            let mut writer_paused =
                serve(record.clone(), snapshot(&record, 0), &LocalDelta::default());
            Arc::make_mut(&mut writer_paused.context).ingest_paused_at = Some(support::now());
            let mut expected = None;
            for (index, resolved) in [quota, paused, writer_paused].into_iter().enumerate() {
                let harness = Harness::with(resolved);
                let router = if index == 2 {
                    crate::http::ingest_router(
                        Arc::new(PauseWriter),
                        harness.control.clone(),
                        support::ring(),
                    )
                    .unwrap()
                } else {
                    harness.router.clone()
                };
                let mut key = if source == SourceClass::PublicBrowser {
                    support::PUBLIC.to_owned()
                } else {
                    format!("Bearer {}", support::BACKEND)
                };
                if staging {
                    key = key.replacen("mlk_prod_", "mlk_stg_", 1);
                }
                let request = Request::post(crate::http::EVENTS_PATH)
                    .header("content-type", "application/json")
                    .header("x-request-id", "quota-pause-comparison")
                    .header(
                        if source == SourceClass::PublicBrowser {
                            "x-metrilark-project"
                        } else {
                            "authorization"
                        },
                        key,
                    )
                    .body(Body::from(event().to_string()))
                    .unwrap();
                let response = support::call_raw(&router, request).await;
                assert_eq!(response.0, 429);
                if let Some(expected) = &expected {
                    assert_eq!(&response, expected);
                } else {
                    expected = Some(response);
                }
            }
        }
    }
}

struct PauseWriter;
impl crate::journal::JournalWriter for PauseWriter {
    async fn write(
        &self,
        mut input: crate::journal::WriteInput,
    ) -> Result<crate::journal::WriteOutput, crate::journal::WriteError> {
        use crate::journal::{Candidate, KeyMatches};
        Arc::make_mut(&mut input.context).ingest_paused_at = Some(support::now());
        // The writer receives a correctly bound paused CP snapshot in the
        // real retry path; rebuild that binding at this HTTP/writer seam.
        let event: crate::validation::Event = serde_json::from_value(event()).unwrap();
        input.candidates = vec![Candidate::prepare(
            0,
            &event,
            &input.tenant,
            &input.context,
            &support::ring(),
            None,
        )];
        crate::decision::resolve_batch(&input, support::now(), &KeyMatches::default())
            .map(|plan| plan.output)
    }
}

#[tokio::test]
async fn a_verified_second_epoch_snapshot_reopens_http() {
    let record = record(SourceClass::PublicBrowser, false);
    let mut snapshot = snapshot(&record, 0);
    snapshot.counted = Some(crate::journal_pg::CountedBoundary {
        epoch: 2,
        txid: None,
    });
    snapshot.quota_epoch_ready = true;
    let harness = Harness::with(serve(record, snapshot, &LocalDelta::default()));
    let (status, _, body) = harness.send(event()).await;
    assert_eq!(status, 202, "{body}");
}

#[tokio::test(start_paused = true)]
async fn a_trial_boundary_with_failed_cp_refresh_still_returns_entitlement_429() {
    use super::fakes::{Reply, Rig};
    use crate::http::{ControlPlane, Lookup};
    let rig = Rig::new();
    rig.clock.step(chrono::Duration::seconds(-1));
    let mut template = record(SourceClass::TrustedServer, false);
    template.plan.state = EntitlementState::Trial {
        trial_eligible: true,
    };
    template.plan.ingest_stops_at = Some(support::now());
    let quota = Arc::make_mut(template.plan.quota.as_mut().unwrap());
    quota.start = support::now() - chrono::Duration::days(30);
    quota.end = support::now();
    let mut snapshot = snapshot(&template, 0);
    snapshot.written_at = rig.now();
    rig.budget
        .set(super::super::source::BudgetRead::snapshot(snapshot));
    rig.loader.shape(|record| *record = template);
    let credential = super::backend(910);
    assert!(matches!(
        rig.core.lookup(&credential).await,
        Lookup::Resolved(_)
    ));
    rig.loader.set(Reply::Fail);
    super::advance(std::time::Duration::from_secs(1)).await;
    let Lookup::Resolved(resolved) = rig.core.lookup(&credential).await else {
        panic!("key remains fresh at quota boundary");
    };
    super::settle().await;
    assert_eq!(
        rig.loader.calls(),
        2,
        "trial boundaries still refresh in the background"
    );
    assert!(resolved.fresh(rig.now()));
    let harness = Harness::with(resolved);
    let (status, _, body) = harness.send(event()).await;
    assert_eq!(status, 429, "{body}");
    assert_eq!(body["code"], "quota_exceeded");
    assert_eq!(harness.writer.calls(), 0);
}

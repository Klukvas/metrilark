//! In-flight cursor regression tests.
use super::*;

#[tokio::test(start_paused = true)]
async fn a_newer_lookup_does_not_invalidate_an_in_flight_quota_check() {
    use super::super::super::{engine::ControlCore, source::BudgetRead};
    use super::super::fakes::{LIMITS, Rig};
    use crate::http::{ControlPlane, Lookup};
    use crate::journal_pg::CountedBoundary;

    for source in [SourceClass::PublicBrowser, SourceClass::TrustedServer] {
        let point = if source == SourceClass::PublicBrowser {
            120_000
        } else {
            150_000
        };
        for count in [0, point - 1, point] {
            let rig = Rig::new();
            let template = record(source, false);
            rig.loader.shape(|record| *record = template.clone());
            let delta = LocalDelta::default();
            let core = ControlCore::new(
                rig.loader.clone(),
                rig.budget.clone(),
                rig.clock.clone(),
                LIMITS,
            )
            .with_local_delta(delta.clone());
            let credential = if source == SourceClass::PublicBrowser {
                super::super::public(913)
            } else {
                super::super::backend(913)
            };
            let mut old = snapshot(&template, 0);
            old.counted = Some(CountedBoundary {
                epoch: 1,
                txid: Some(41),
            });
            rig.budget.set(BudgetRead::snapshot(old.clone()));
            let Lookup::Resolved(in_flight) = core.lookup(&credential).await else {
                panic!("initial lookup");
            };
            let mut current = snapshot(&template, count);
            current.counted = Some(CountedBoundary {
                epoch: 1,
                txid: Some(42),
            });
            rig.budget.set(BudgetRead::snapshot(current));
            super::super::advance(std::time::Duration::from_secs(2)).await;
            core.lookup(&credential).await;
            // The fresh cache can answer immediately while its due read runs.
            tokio::task::yield_now().await;
            core.lookup(&credential).await;

            if count == point - 1 {
                delta.record(
                    1,
                    42,
                    &[QuotaCell {
                        organization_id: template.tenant.organization_id,
                        env_kind: 1,
                        source_class: 2,
                        bill_class: 1,
                    }],
                    support::now(),
                );
            }

            let harness = Harness::with(in_flight);
            let (status, _, body) = harness.send(event()).await;
            assert_eq!(
                status,
                if count == 0 { 202 } else { 429 },
                "{source:?}: {body}"
            );
            if count == 0 {
                assert_eq!(body["results"][0]["status"], "accepted");
            } else {
                assert_eq!(body["code"], "quota_exceeded");
                assert_eq!(body["scope"], "organization");
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_retry_without_a_fresh_complete_current_pair_stays_unavailable() {
    use super::super::super::{budget::BudgetCell, source::BudgetRead};
    use super::super::fakes::open_budget_source;
    use crate::journal_pg::CountedBoundary;
    use std::time::Duration;

    for source in [SourceClass::PublicBrowser, SourceClass::TrustedServer] {
        for invalid in ["stale", "missing", "seed", "window", "cells", "epoch"] {
            let template = record(source, false);
            let delta = LocalDelta::default();
            let mut old = snapshot(&template, 0);
            old.counted = Some(CountedBoundary {
                epoch: 1,
                txid: Some(41),
            });
            let source = open_budget_source();
            source.set(BudgetRead::snapshot(old.clone()));
            let cell = BudgetCell::new(source.clone());
            let observed = cell
                .observe(tokio::time::Instant::now() + Duration::from_secs(1))
                .await;
            let resolved = overlay(
                template.clone(),
                &observed,
                support::now(),
                &delta,
                Some(cell.reader()),
            );
            let mut current = old;
            current.counted = Some(CountedBoundary {
                epoch: 1,
                txid: Some(42),
            });
            // A different lookup has already consumed this newer cut.
            assert!(delta.uncounted(current.counted.unwrap()).is_some());
            match invalid {
                "seed" => current.quota_epoch_ready = false,
                "window" => current.written_at = support::now() - chrono::Duration::days(1),
                "cells" => current.quota.clear(),
                "epoch" => current.counted.as_mut().unwrap().epoch = 2,
                "stale" => current.server_age_ms = 30_001,
                _ => {}
            }
            source.set(if invalid == "missing" {
                BudgetRead::NoGlobalRow
            } else {
                BudgetRead::snapshot(current)
            });
            super::super::advance(Duration::from_secs(2)).await;
            cell.observe(tokio::time::Instant::now() + Duration::from_secs(1))
                .await;
            super::super::settle().await;
            let harness = Harness::with(resolved);
            let (status, _, body) = harness.send(event()).await;
            assert_eq!(status, 503, "{invalid}: {body}");
            assert_eq!(body["code"], "temporarily_unavailable");
            assert_eq!(harness.writer.journal.snapshot().records.len(), 0);
        }
    }
}

//! The budget verdict is laid over every serve from the shared snapshot.
use super::fakes::{Rig, key_share_full, low_volume, open_budget, start};
use super::{advance, millis, public, secs, served, settle};
use crate::http::{RequestAdmission, Resolved};
use crate::journal::{RefusalCode, Step6Witness, UnavailableReason};
use crate::journal_pg::BudgetSnapshot;
use crate::pg_control::source::BudgetRead;
use chrono::{DateTime, Duration as Signed, Utc};

fn assert_open(record: &Resolved, now: DateTime<Utc>) {
    assert_eq!(record.budget_refusal, None);
    assert!(
        record.context.budgets.coverage.contains(now),
        "budget window {:?} must cover {now}",
        record.context.budgets.coverage
    );
    assert!(matches!(
        record.admission,
        Some(RequestAdmission::Admitted { .. })
    ));
    assert!(matches!(
        record.context.step6,
        Some(Step6Witness::Admitted { .. })
    ));
}

/// Before the fix the verdict was frozen into the cached record with a window
/// of `[load, load + 30 s]`: at 31 s the writer answered `BudgetSnapshotStale`.
#[tokio::test(start_paused = true)]
async fn a_cached_record_carries_the_current_verdict_at_31_and_59_seconds() {
    let rig = Rig::new();
    let key = public(1);
    assert_open(&served(&rig, &key).await, rig.now());
    advance(secs(31)).await;
    assert_open(&served(&rig, &key).await, rig.now());
    advance(secs(28)).await;
    assert_open(&served(&rig, &key).await, rig.now());
    assert_eq!(
        rig.loader.calls(),
        1,
        "the record itself was never reloaded"
    );
}

/// Changes the snapshot 0.5 s after the last read started; at the next due
/// re-read serves once (starting it), lets it finish, and serves again.
async fn after_reread(rig: &Rig, change: BudgetSnapshot) -> Resolved {
    advance(millis(500)).await;
    let changed = rig.now();
    rig.budget.set(BudgetRead::snapshot(change));
    advance(millis(1_500)).await;
    let key = public(1);
    served(rig, &key).await;
    settle().await;
    let record = served(rig, &key).await;
    assert!(rig.now() - changed <= Signed::seconds(2));
    record
}

#[tokio::test(start_paused = true)]
async fn refusals_follow_the_snapshot_within_two_seconds_without_a_reload() {
    let rig = Rig::new();
    assert_open(&served(&rig, &public(1)).await, rig.now());
    let refused = after_reread(&rig, low_volume()).await;
    assert_eq!(refused.budget_refusal, Some(UnavailableReason::VolumeLow));
    assert!(refused.admission.is_none());
    let reopened = after_reread(&rig, open_budget()).await;
    assert_open(&reopened, rig.now());
    let limited = after_reread(&rig, key_share_full()).await;
    let expected = (RefusalCode::RateLimited, 60);
    assert!(matches!(
        limited.admission,
        Some(RequestAdmission::Refused { code, retry_after }) if (code, retry_after) == expected
    ));
    assert!(matches!(
        limited.context.step6,
        Some(Step6Witness::Refused { code, retry_after }) if (code, retry_after) == expected
    ));
    assert_eq!(limited.budget_refusal, None);
    assert_eq!(rig.loader.calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_snapshot_is_read_at_most_once_per_two_seconds() {
    let rig = Rig::new();
    let key = public(1);
    for _ in 0..100 {
        for _ in 0..5 {
            served(&rig, &key).await;
        }
        advance(millis(100)).await;
    }
    // Reads started at 0, 2, 4, 6 and 8 s of the 10 s run.
    assert_eq!(rig.budget.reads(), 5);
}

#[tokio::test(start_paused = true)]
async fn a_failed_read_keeps_the_last_snapshot_until_it_is_30_seconds_old() {
    let rig = Rig::new();
    let key = public(1);
    served(&rig, &key).await;
    rig.budget.set(BudgetRead::Failed);
    for _ in 0..15 {
        advance(secs(2)).await;
        let record = served(&rig, &key).await;
        assert_eq!(record.budget_refusal, None);
        // The window belongs to the snapshot written at the start, not to now.
        let window = &record.context.budgets.coverage;
        assert_eq!(window.from, start() - Signed::seconds(1));
        assert_eq!(window.until, start() + Signed::seconds(30));
    }
    assert!(rig.budget.reads() > 10);
    advance(secs(1)).await;
    let stale = served(&rig, &key).await;
    assert_eq!(
        stale.budget_refusal,
        Some(UnavailableReason::BudgetSnapshotStale)
    );
    assert!(rig.now() >= stale.context.budgets.coverage.until);
}

#[tokio::test(start_paused = true)]
async fn no_successful_read_yet_is_missing() {
    for reply in [BudgetRead::Failed, BudgetRead::NoGlobalRow] {
        let rig = Rig::new();
        rig.budget.set(reply);
        let record = served(&rig, &public(1)).await;
        assert_eq!(
            record.budget_refusal,
            Some(UnavailableReason::BudgetSnapshotMissing)
        );
        assert!(rig.now() < record.context.budgets.coverage.from);
        assert!(record.admission.is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn the_window_is_counted_from_the_snapshot_age() {
    let rig = Rig::new();
    rig.budget.set(BudgetRead::snapshot(BudgetSnapshot {
        server_age_ms: 5_000,
        ..open_budget()
    }));
    let record = served(&rig, &public(1)).await;
    let window = &record.context.budgets.coverage;
    assert_eq!(window.from, start() - Signed::seconds(6));
    assert_eq!(window.until, start() + Signed::seconds(25));
    advance(secs(26)).await;
    let aged = served(&rig, &public(1)).await;
    // Re-read at 26 s: the same snapshot again, now written at the re-read.
    assert_eq!(aged.budget_refusal, None);
}
#[tokio::test(start_paused = true)]
async fn admission_snapshot_retains_hysteresis_between_fresh_sampler_cuts_and_expires() {
    use super::fakes::ORGANIZATION;
    use crate::http::ControlPlane;
    let rig = Rig::new();
    served(&rig, &public(1)).await;
    for (permille, limited) in [(800, true), (750, true), (700, true), (699, false)] {
        let mut snapshot = open_budget();
        let bytes = crate::budget_sampler::limits().organization_key_bytes;
        snapshot
            .organizations
            .entry(ORGANIZATION)
            .or_default()
            .key_bytes = (u128::from(bytes) * permille).div_ceil(1000) as u64;
        after_reread(&rig, snapshot).await;
        let observed = rig.core.admission_snapshot().unwrap().unwrap();
        assert_eq!(
            observed.limited_organizations.contains(&ORGANIZATION),
            limited
        );
    }
    rig.budget.set(BudgetRead::Failed);
    advance(secs(31)).await;
    assert!(rig.core.admission_snapshot().is_err());
}
#[tokio::test(start_paused = true)]
async fn body_recheck_replaces_old_full_share_grant_and_step_six_witness() {
    use crate::http::ControlPlane;
    let rig = Rig::new();
    served(&rig, &public(1)).await;
    let full = after_reread(&rig, key_share_full()).await;
    assert!(matches!(
        full.admission,
        Some(RequestAdmission::Refused { .. })
    ));
    after_reread(&rig, open_budget()).await;
    let (current, _) = rig.core.recheck_admission(full);
    assert!(matches!(
        current.admission,
        Some(RequestAdmission::Admitted { .. })
    ));
    assert!(matches!(
        current.context.step6,
        Some(Step6Witness::Admitted { .. })
    ));
}
#[tokio::test(start_paused = true)]
async fn missing_and_stale_sampler_rows_cannot_clear_the_key_share_latch() {
    use super::fakes::ORGANIZATION;
    use crate::http::ControlPlane;
    let rig = Rig::new();
    served(&rig, &public(1)).await;
    let at_share = |permille: u128| {
        let mut snapshot = open_budget();
        let bytes = crate::budget_sampler::limits().organization_key_bytes;
        snapshot
            .organizations
            .entry(ORGANIZATION)
            .or_default()
            .key_bytes = (u128::from(bytes) * permille).div_ceil(1000) as u64;
        snapshot
    };
    after_reread(&rig, at_share(800)).await;
    rig.budget.set(BudgetRead::NoGlobalRow);
    advance(secs(2)).await;
    served(&rig, &public(1)).await;
    settle().await;
    assert!(rig.core.admission_snapshot().is_err());
    after_reread(&rig, at_share(750)).await;
    assert!(
        rig.core
            .admission_snapshot()
            .unwrap()
            .unwrap()
            .limited_organizations
            .contains(&ORGANIZATION)
    );
    let mut stale = at_share(0);
    stale.server_age_ms = 30_001;
    after_reread(&rig, stale).await;
    assert!(rig.core.admission_snapshot().is_err());
    after_reread(&rig, at_share(750)).await;
    assert!(
        rig.core
            .admission_snapshot()
            .unwrap()
            .unwrap()
            .limited_organizations
            .contains(&ORGANIZATION)
    );
    after_reread(&rig, at_share(699)).await;
    assert!(
        !rig.core
            .admission_snapshot()
            .unwrap()
            .unwrap()
            .limited_organizations
            .contains(&ORGANIZATION)
    );
}
#[tokio::test(start_paused = true)]
async fn invalid_publications_revoke_old_owned_live_counts_but_failed_reads_keep_them() {
    use crate::http::ControlPlane;
    for scenario in 0..3 {
        let failed = scenario == 2;
        let rig = Rig::new();
        served(&rig, &public(1)).await;
        let rates = std::sync::Arc::new(crate::admission::RateLimits::default());
        rig.core
            .attach_rate_limits(std::sync::Arc::downgrade(&rates));
        let old = rig.core.admission_snapshot().unwrap().unwrap();
        rig.budget.set(match scenario {
            0 => BudgetRead::NoGlobalRow,
            1 => {
                let mut stale = open_budget();
                stale.server_age_ms = 30_001;
                BudgetRead::snapshot(stale)
            }
            _ => BudgetRead::Failed,
        });
        advance(secs(2)).await;
        served(&rig, &public(1)).await;
        settle().await;
        let ip = Some("192.0.2.1".parse().unwrap());
        for _ in 0..275 {
            rates.request(ip, Some(&old)).unwrap();
        }
        assert_eq!(rates.request(ip, Some(&old)).is_ok(), failed);
    }
}

use super::{BudgetRefusal, evaluate, signals};
use crate::budget_sampler::{Lane, Mode, limits};
use crate::journal_pg::budget::{BudgetSnapshot, GlobalBudget, Observation, OrganizationBudget};
use std::collections::HashMap;
use uuid::Uuid;

const ORG: Uuid = Uuid::from_u128(7);
const OTHER: Uuid = Uuid::from_u128(8);

fn healthy() -> BudgetSnapshot {
    BudgetSnapshot {
        global: GlobalBudget {
            unprocessed_bytes: 0,
            side_pool_bytes: 0,
            key_bytes: 0,
            free_bytes: 100 << 30,
            mode: Mode::Synchronous,
            n_live: 2,
            horizon_lag_ms: 0,
        },
        organizations: HashMap::new(),
        quota: HashMap::new(),
        counted: None,
        quota_epoch_ready: false,
        written_at: chrono::DateTime::UNIX_EPOCH,
        server_age_ms: 0,
    }
}

fn fresh(snapshot: &BudgetSnapshot) -> Observation<'_> {
    Observation::Fresh {
        snapshot,
        age_ms: 0,
    }
}

fn with_org(mut snapshot: BudgetSnapshot, budget: OrganizationBudget) -> BudgetSnapshot {
    snapshot.organizations.insert(ORG, budget);
    snapshot
}

/// Every condition true at once, then removed one by one in check order.
#[test]
fn refusals_follow_the_closed_order() {
    let l = limits();
    let all_bad = with_org(
        BudgetSnapshot {
            global: GlobalBudget {
                unprocessed_bytes: l.journal_bytes,
                side_pool_bytes: l.side_pool_bytes,
                key_bytes: l.key_bytes,
                free_bytes: l.free_min_bytes - 1,
                horizon_lag_ms: 180_001,
                ..healthy().global
            },
            ..healthy()
        },
        OrganizationBudget {
            unprocessed_bytes: l.organization_journal_bytes,
            side_bytes: l.organization_side_bytes,
            key_bytes: l.organization_key_bytes,
        },
    );
    assert_eq!(
        evaluate(Observation::Missing, ORG, Lane::Side),
        Err(BudgetRefusal::Missing)
    );
    assert_eq!(
        evaluate(Observation::Stale, ORG, Lane::Side),
        Err(BudgetRefusal::Stale)
    );
    let mut snapshot = all_bad;
    type Clear = fn(&mut BudgetSnapshot);
    let steps: [(BudgetRefusal, Clear); 7] = [
        (BudgetRefusal::VolumeLow, |s| {
            s.global.free_bytes = 100 << 30
        }),
        (BudgetRefusal::JournalFull, |s| {
            s.global.unprocessed_bytes = 0
        }),
        (BudgetRefusal::KeyBudget, |s| s.global.key_bytes = 0),
        (BudgetRefusal::HorizonStalledAll, |s| {
            s.global.horizon_lag_ms = 0
        }),
        (BudgetRefusal::OrganizationJournalShare, |s| {
            s.organizations
                .entry(ORG)
                .and_modify(|o| o.unprocessed_bytes = 0);
        }),
        (BudgetRefusal::SideStagingPool, |s| {
            s.global.side_pool_bytes = 0
        }),
        (BudgetRefusal::OrganizationSideShare, |s| {
            s.organizations.entry(ORG).and_modify(|o| o.side_bytes = 0);
        }),
    ];
    for (expected, clear) in steps {
        assert_eq!(evaluate(fresh(&snapshot), ORG, Lane::Side), Err(expected));
        clear(&mut snapshot);
    }
    assert_eq!(evaluate(fresh(&snapshot), ORG, Lane::Side), Ok(()));
    assert_eq!(BudgetRefusal::ALL.len(), 9);
}

/// К-9: side pool and the organization side share never refuse lane 1.
#[test]
fn side_limits_apply_to_lane_two_only() {
    let l = limits();
    let mut snapshot = with_org(
        healthy(),
        OrganizationBudget {
            side_bytes: l.organization_side_bytes,
            ..Default::default()
        },
    );
    assert_eq!(evaluate(fresh(&snapshot), ORG, Lane::Main), Ok(()));
    assert_eq!(
        evaluate(fresh(&snapshot), ORG, Lane::Side),
        Err(BudgetRefusal::OrganizationSideShare)
    );
    assert_eq!(
        evaluate(fresh(&snapshot), OTHER, Lane::Side),
        Ok(()),
        "another organization keeps staging"
    );
    snapshot.global.side_pool_bytes = l.side_pool_bytes;
    assert_eq!(
        evaluate(fresh(&snapshot), OTHER, Lane::Side),
        Err(BudgetRefusal::SideStagingPool)
    );
    assert_eq!(evaluate(fresh(&snapshot), OTHER, Lane::Main), Ok(()));
}

/// Each limit at −1 / 0 / +1 through the verdict itself.
#[test]
fn every_boundary_is_exact() {
    let l = limits();
    type Set = fn(&mut BudgetSnapshot, u64);
    let cases: [(u64, Set, BudgetRefusal); 6] = [
        (
            l.journal_bytes,
            |s, v| s.global.unprocessed_bytes = v,
            BudgetRefusal::JournalFull,
        ),
        (
            l.key_bytes,
            |s, v| s.global.key_bytes = v,
            BudgetRefusal::KeyBudget,
        ),
        (
            l.side_pool_bytes,
            |s, v| s.global.side_pool_bytes = v,
            BudgetRefusal::SideStagingPool,
        ),
        (
            l.organization_journal_bytes,
            |s, v| {
                s.organizations.insert(
                    ORG,
                    OrganizationBudget {
                        unprocessed_bytes: v,
                        ..Default::default()
                    },
                );
            },
            BudgetRefusal::OrganizationJournalShare,
        ),
        (
            l.organization_side_bytes,
            |s, v| {
                s.organizations.insert(
                    ORG,
                    OrganizationBudget {
                        side_bytes: v,
                        ..Default::default()
                    },
                );
            },
            BudgetRefusal::OrganizationSideShare,
        ),
        (
            180_000,
            |s, v| s.global.horizon_lag_ms = v + 1,
            BudgetRefusal::HorizonStalledAll,
        ),
    ];
    for (limit, set, refusal) in cases {
        for (value, refused) in [(limit - 1, false), (limit, true), (limit + 1, true)] {
            let mut snapshot = healthy();
            set(&mut snapshot, value);
            let expected = if refused { Err(refusal) } else { Ok(()) };
            assert_eq!(
                evaluate(fresh(&snapshot), ORG, Lane::Side),
                expected,
                "{refusal:?} at {value}"
            );
        }
    }
    for (free, expected) in [
        (l.free_min_bytes - 1, Err(BudgetRefusal::VolumeLow)),
        (l.free_min_bytes, Ok(())),
        (l.free_min_bytes + 1, Ok(())),
    ] {
        let mut snapshot = healthy();
        snapshot.global.free_bytes = free;
        assert_eq!(
            evaluate(fresh(&snapshot), ORG, Lane::Main),
            expected,
            "free {free}"
        );
    }
}

#[test]
fn signals_report_lag_and_key_share_without_refusing() {
    let l = limits();
    let mut snapshot = with_org(
        healthy(),
        OrganizationBudget {
            key_bytes: l.organization_key_flag_bytes - 1,
            ..Default::default()
        },
    );
    snapshot.global.horizon_lag_ms = 60_000;
    let quiet = signals(&snapshot, ORG);
    assert!(!quiet.horizon_alert && !quiet.organization_key_flag && !quiet.organization_key_full);
    assert_eq!(quiet.organization_key_permille, 799);
    snapshot.global.horizon_lag_ms = 60_001;
    snapshot.organizations.insert(
        ORG,
        OrganizationBudget {
            key_bytes: l.organization_key_flag_bytes,
            ..Default::default()
        },
    );
    let flagged = signals(&snapshot, ORG);
    assert!(
        flagged.horizon_alert && flagged.organization_key_flag && !flagged.organization_key_full
    );
    snapshot.organizations.insert(
        ORG,
        OrganizationBudget {
            key_bytes: l.organization_key_bytes,
            ..Default::default()
        },
    );
    let full = signals(&snapshot, ORG);
    assert!(full.organization_key_full);
    assert_eq!(full.organization_key_permille, 1_000);
    assert_eq!(
        evaluate(fresh(&snapshot), ORG, Lane::Main),
        Ok(()),
        "429 belongs to 2-02/2-03"
    );
    assert_eq!(
        signals(&snapshot, OTHER).organization_key_bytes,
        0,
        "no row: zero"
    );
}

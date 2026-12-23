//! A new organization's `budget_snapshot_missing` reaches the sampler's set;
//! an organization with published rows never does.
use super::super::engine::ControlCore;
use super::super::source::BudgetRead;
use super::fakes::{LIMITS, Rig};
use super::quota::{record, snapshot};
use crate::SourceClass;
use crate::budget_sampler::UnpublishedOrganizations;
use crate::http::{ControlPlane, Lookup};
use crate::journal::UnavailableReason;
use crate::journal_pg::LocalDelta;
use std::sync::Arc;

#[tokio::test(start_paused = true)]
async fn a_refusal_for_missing_quota_rows_asks_the_sampler_early() {
    let template = record(SourceClass::PublicBrowser, false);
    let organization = template.tenant.organization_id;
    for rows_published in [false, true] {
        let rig = Rig::new();
        rig.loader.shape(|record| *record = template.clone());
        let mut budget = snapshot(&template, 0);
        if !rows_published {
            budget.quota.clear();
        }
        rig.budget.set(BudgetRead::snapshot(budget));
        let unpublished = Arc::new(UnpublishedOrganizations::default());
        let core = ControlCore::new(
            rig.loader.clone(),
            rig.budget.clone(),
            rig.clock.clone(),
            LIMITS,
        )
        .with_local_delta(LocalDelta::default())
        .with_unpublished(unpublished.clone());
        let Lookup::Resolved(resolved) = core.lookup(&super::public(813)).await else {
            panic!("healthy key and budget should resolve");
        };
        let noted = unpublished.take();
        if rows_published {
            assert_eq!(resolved.budget_refusal, None);
            assert!(noted.is_empty(), "a published organization asks nothing");
        } else {
            assert_eq!(
                resolved.budget_refusal,
                Some(UnavailableReason::BudgetSnapshotMissing)
            );
            assert_eq!(noted.into_iter().collect::<Vec<_>>(), [organization]);
        }
    }
}

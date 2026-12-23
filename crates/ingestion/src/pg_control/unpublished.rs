//! Which refused admission asks the sampler for an early CP window read
//! (see `budget_sampler::UnpublishedOrganizations`).
use crate::journal::UnavailableReason;
use crate::journal_pg::{QuotaCell, QuotaCount};
use std::collections::HashMap;
use uuid::Uuid;

/// The organization refused `budget_snapshot_missing` while a fresh snapshot
/// carries none of its quota rows: the sampler has not read its window yet.
/// The sampler publishes all twelve cells of an organization together, so
/// one absent cell stands for all.
pub(super) fn refused_unpublished(
    refusal: Option<UnavailableReason>,
    organization: Uuid,
    quota: &HashMap<QuotaCell, QuotaCount>,
) -> Option<Uuid> {
    if refusal != Some(UnavailableReason::BudgetSnapshotMissing) {
        return None;
    }
    let cell = QuotaCell {
        organization_id: organization,
        env_kind: 1,
        source_class: 1,
        bill_class: 1,
    };
    (!quota.contains_key(&cell)).then_some(organization)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    const ORGANIZATION: Uuid = Uuid::from_u128(7);

    fn published() -> HashMap<QuotaCell, QuotaCount> {
        let cell = QuotaCell {
            organization_id: ORGANIZATION,
            env_kind: 1,
            source_class: 1,
            bill_class: 1,
        };
        let count = QuotaCount {
            window_start: Utc::now(),
            count: 0,
        };
        HashMap::from([(cell, count)])
    }

    #[test]
    fn only_a_snapshot_missing_refusal_without_rows_asks_early() {
        let missing = Some(UnavailableReason::BudgetSnapshotMissing);
        assert_eq!(
            refused_unpublished(missing, ORGANIZATION, &HashMap::new()),
            Some(ORGANIZATION)
        );
        assert_eq!(
            refused_unpublished(missing, ORGANIZATION, &published()),
            None,
            "rows exist: the window itself is off, the CP read would not help"
        );
        assert_eq!(
            refused_unpublished(None, ORGANIZATION, &HashMap::new()),
            None
        );
        assert_eq!(
            refused_unpublished(
                Some(UnavailableReason::BudgetSnapshotStale),
                ORGANIZATION,
                &HashMap::new()
            ),
            None
        );
    }
}

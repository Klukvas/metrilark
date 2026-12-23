//! One coherent in-memory sampler cut, with process-local 80/70 hysteresis.
use crate::journal_pg::BudgetSnapshot;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{collections::HashSet, sync::Arc};
use tokio::time::Instant;
use uuid::Uuid;
static REVISION: AtomicU64 = AtomicU64::new(1);
pub(crate) fn next_revision() -> u64 {
    REVISION.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Debug)]
pub struct AdmissionSnapshot {
    pub budget: Arc<BudgetSnapshot>,
    pub(crate) revision: u64,
    pub(crate) valid_until: Instant,
    pub limited_organizations: Arc<HashSet<Uuid>>,
}
impl AdmissionSnapshot {
    pub(crate) fn update(
        budget: Arc<BudgetSnapshot>,
        previous: &HashSet<Uuid>,
        read_at: Instant,
    ) -> Self {
        let is_fresh = crate::journal_pg::freshness(
            budget.server_age_ms,
            Instant::now().saturating_duration_since(read_at),
        )
        .is_some();
        let mut limited: HashSet<_> = previous
            .iter()
            .copied()
            .filter(|organization| {
                !is_fresh
                    || crate::journal_pg::signals(&budget, *organization).organization_key_permille
                        >= 700
            })
            .collect();
        limited.extend(budget.organizations.keys().copied().filter(|organization| {
            is_fresh
                && crate::journal_pg::signals(&budget, *organization).organization_key_permille
                    >= 800
        }));
        Self {
            revision: next_revision(),
            valid_until: read_at
                + crate::budget_sampler::SNAPSHOT_MAX_AGE.saturating_sub(
                    std::time::Duration::from_millis(
                        u64::try_from(budget.server_age_ms).unwrap_or(0),
                    ),
                ),
            budget,
            limited_organizations: Arc::new(limited),
        }
    }
}

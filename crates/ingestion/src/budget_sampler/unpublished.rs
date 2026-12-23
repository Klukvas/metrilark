//! Organizations admission refused only because the sampler has not yet
//! published their quota rows (ADR-0004 п. 6; `budget_snapshot_missing`).
//!
//! A new organization has no journal rows, so the sampler's own discovery
//! (organizations counted by a cycle) never sees it, and it would wait for the
//! minute read of the CP windows. Admission notes it here on the request path;
//! the leader's sampler drains the set before its next cycle and asks the CP
//! early, under the bounds of [`super::quota_cache`] (at most
//! `EARLY_UNKNOWN_LIMIT` early reads a minute, five seconds apart, organizations
//! the CP did not list are remembered as absent). A flood of IDs therefore adds
//! no CP query. Only the leader instance drains: another instance's refusals
//! wait for its own leadership or for the normal minute read.
use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};
use uuid::Uuid;

/// The bound of one cycle's own discovery; beyond it notes are dropped until
/// the sampler drains the set.
pub const UNPUBLISHED_LIMIT: usize = 64;

#[derive(Debug, Default)]
pub struct UnpublishedOrganizations {
    noted: Mutex<BTreeSet<Uuid>>,
}

impl UnpublishedOrganizations {
    pub fn note(&self, organization: Uuid) {
        let mut noted = self.noted.lock().unwrap_or_else(PoisonError::into_inner);
        if noted.len() < UNPUBLISHED_LIMIT {
            noted.insert(organization);
        }
    }

    pub(crate) fn take(&self) -> BTreeSet<Uuid> {
        std::mem::take(&mut *self.noted.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_are_bounded_deduplicated_and_drained_once() {
        let unpublished = UnpublishedOrganizations::default();
        for organization in 0..(UNPUBLISHED_LIMIT as u128 + 10) {
            unpublished.note(Uuid::from_u128(organization));
            unpublished.note(Uuid::from_u128(organization));
        }
        assert_eq!(unpublished.take().len(), UNPUBLISHED_LIMIT);
        assert!(unpublished.take().is_empty(), "drained");
    }
}

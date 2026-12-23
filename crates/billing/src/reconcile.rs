//! What the reconciliation with the provider decides (4-04 S12, ADR-0004,
//! ADR-0008 п. 13): `api billing-reconcile --since` of restore step 10 and
//! the daily pass in the API (D-17) read every subscription from the
//! provider first and write only if every read answered (D-16).
use crate::adapter::AdapterError;
use crate::state::SubscriptionRow;
use std::time::Duration;

/// How often the API reconciles in the background (D-17).
pub const DAILY_RECONCILE_PERIOD: Duration = Duration::from_secs(24 * 60 * 60);

/// A `pending` checkout older than this is asked about at the provider: its
/// `checkout.*` webhook, retried by the provider for minutes, is taken as
/// lost. Younger ones may still be on the payment page or in delivery.
pub const CHECKOUT_FETCH_AFTER: chrono::TimeDelta = chrono::TimeDelta::hours(1);

/// How a reconciliation ended; its exit code is what restore step 10 reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// Every subscription read and written: 0.
    Reconciled,
    /// A provider read failed: nothing was written, 75 (`EX_TEMPFAIL`).
    ProviderUnavailable,
    /// The database or the configuration failed: 1.
    Failed,
}

impl Ending {
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Reconciled => 0,
            Self::ProviderUnavailable => 75,
            Self::Failed => 1,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reconciled => "reconciled",
            Self::ProviderUnavailable => "provider_unavailable",
            Self::Failed => "failed",
        }
    }
}

/// Why one provider read gave no subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchFailure {
    /// The provider answered that it has no such subscription: counted and
    /// left as stored, the others are still reconciled.
    Missing,
    /// No answer: the whole reconciliation writes nothing.
    Unavailable,
}

/// `None` is a read that timed out.
pub fn fetch_failure(error: Option<AdapterError>) -> FetchFailure {
    match error {
        Some(AdapterError::Refused) => FetchFailure::Missing,
        Some(AdapterError::Unavailable | AdapterError::InvalidResponse) | None => {
            FetchFailure::Unavailable
        }
    }
}

/// What the provider's row means for the stored one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing to write: a repeated reconciliation changes nothing.
    Unchanged,
    /// Write the provider's row. `resumed`: the owner dropped a scheduled
    /// cancel at the provider, as a lost `subscription.resumed` would say,
    /// so a deletion's flag is reset the same way (ADR-0007 п. 6).
    Changed { resumed: bool },
}

pub fn verdict(stored: &SubscriptionRow, provider: &SubscriptionRow) -> Verdict {
    if stored == provider {
        return Verdict::Unchanged;
    }
    Verdict::Changed {
        resumed: stored.cancel_at_period_end && !provider.cancel_at_period_end,
    }
}

#[cfg(test)]
mod tests;

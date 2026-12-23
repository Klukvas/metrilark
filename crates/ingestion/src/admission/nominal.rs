//! Service-wide values from ADR-0004 §5. No per-instance constants elsewhere.
use super::bucket::Limit;
#[derive(Clone, Copy)]
pub(super) struct Nominal {
    pub rate: u32,
    pub capacity: u32,
}
impl Nominal {
    pub fn limit(self, n_live: Option<u64>) -> Limit {
        Limit::scaled(self.rate, self.capacity, n_live)
    }
}
pub(super) const SCALE: f64 = 1.1;
pub(super) const UNKNOWN_LIVE: u64 = 2;
pub(super) const IP_REQUEST: Nominal = Nominal {
    rate: 50,
    capacity: 500,
};
pub(super) const IP_EVENTS: Nominal = Nominal {
    rate: 50,
    capacity: 1500,
};
pub(super) const PROJECT_PAID: Nominal = Nominal {
    rate: 100,
    capacity: 12000,
};
pub(super) const PROJECT_TRIAL: Nominal = Nominal {
    rate: 20,
    capacity: 2400,
};
pub(super) const ORGANIZATION_PAID: Nominal = Nominal {
    rate: 200,
    capacity: 12000,
};
pub(super) const ORGANIZATION_TRIAL: Nominal = Nominal {
    rate: 20,
    capacity: 2400,
};
pub(super) const KEY_SHARE: Nominal = Nominal {
    rate: 15,
    capacity: 900,
};
pub(super) const STAGING: Nominal = Nominal {
    rate: 10,
    capacity: 600,
};
pub(super) const ORGANIZATION_STAGING: Nominal = Nominal {
    rate: 20,
    capacity: 1200,
};
pub(super) const DIAGNOSTIC: Nominal = Nominal {
    rate: 1,
    capacity: 60,
};
pub(super) const DIAGNOSTIC_HOUR: Nominal = Nominal {
    rate: 200,
    capacity: 200,
};
pub(super) const OVERFLOW: Nominal = Nominal {
    rate: 200,
    capacity: 2000,
};
pub(super) const GLOBAL: Nominal = Nominal {
    rate: 600,
    capacity: 600,
};
/// The global ceiling of one instance. Past 660 live instances the scaled
/// capacity drops below one event; a zero burst would refuse every request
/// with GlobalCeiling, and a debt clamped below one event would refill early.
pub(super) fn global(n_live: Option<u64>) -> Limit {
    let limit = GLOBAL.limit(n_live);
    Limit {
        capacity: limit.capacity.max(1.0),
        ..limit
    }
}

/// One failed-search limiter (ADR-0004 п. 5): the prefix limit is an hourly
/// rate, the service limit a per-second one.
#[derive(Clone, Copy)]
pub(super) struct FailedPolicy {
    pub prefix: fn(Option<u64>) -> Limit,
    pub service: Nominal,
}
/// Failed diagnostic token searches: unknown, foreign, wrong-environment
/// tokens, bad format or CRC.
pub(super) const FAILED_TOKEN: FailedPolicy = FailedPolicy {
    prefix: |live| hourly(20, 5, live),
    service: Nominal {
        rate: 10,
        capacity: 100,
    },
};
/// Failed public identifier searches: a primary read that found no project.
/// Separate buckets: an enumeration of one kind never spends the other. A
/// reservation holds a unit until its search ends, so the service capacity
/// also caps the misses awaiting the control plane: 55 per instance at
/// n_live = 1, about a fifth of `max_in_flight` (owner, 2026-12-02).
pub(super) const FAILED_PUBLIC_ID: FailedPolicy = FailedPolicy {
    prefix: |live| hourly(60, 20, live),
    service: Nominal {
        rate: 20,
        capacity: 50,
    },
};
/// Failed backend key searches (SEC-01, 5-01): a primary read that found no
/// key. ADR-0004 gives no figures for them, so this ticket takes the public
/// identifier ones, with buckets of their own: an enumeration of one kind
/// never spends another.
pub(super) const FAILED_BACKEND_KEY: FailedPolicy = FailedPolicy {
    prefix: |live| hourly(60, 20, live),
    service: Nominal {
        rate: 20,
        capacity: 50,
    },
};
fn hourly(per_hour: u32, capacity: u32, n_live: Option<u64>) -> Limit {
    let mut limit = Limit::scaled(per_hour, capacity, n_live);
    limit.rate /= 3600.0;
    limit
}

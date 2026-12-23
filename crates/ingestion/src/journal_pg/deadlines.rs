//! Monotonic deadlines of the ingest transaction (ADR-0001 §7).
use std::time::Duration;
use tokio::time::Instant;

/// Product values are fixed; only `test-hooks` builds may shorten them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deadlines {
    /// BEGIN only within this time of the complete body.
    pub(crate) begin: Duration,
    /// ACK only if COMMIT (and the barrier) returned within this time of the body.
    pub(crate) ack: Duration,
    /// Active SQL transaction bound before COMMIT (mirrors role `transaction_timeout`).
    pub(crate) transaction: Duration,
    /// No-insert LSN barrier bound, from the flush LSN sample.
    pub(crate) barrier: Duration,
    /// Barrier poll period.
    pub(crate) barrier_poll: Duration,
    /// A barrier poll starts only with at least this much left before the deadline.
    pub(crate) barrier_last_poll: Duration,
    /// ROLLBACK bound after a known refusal; past it the connection is discarded.
    pub(crate) rollback: Duration,
}

impl Deadlines {
    pub const PRODUCTION: Self = Self {
        begin: Duration::from_secs(2),
        ack: Duration::from_secs(25),
        transaction: Duration::from_secs(8),
        barrier: Duration::from_secs(2),
        barrier_poll: Duration::from_millis(5),
        barrier_last_poll: Duration::from_millis(50),
        rollback: Duration::from_secs(1),
    };

    /// Shortened deadlines for the E3 fault tests; never available in production.
    #[cfg(feature = "test-hooks")]
    pub const fn for_tests(
        begin: Duration,
        ack: Duration,
        transaction: Duration,
        barrier: Duration,
    ) -> Self {
        Self {
            begin,
            ack,
            transaction,
            barrier,
            barrier_poll: Duration::from_millis(5),
            barrier_last_poll: Duration::from_millis(50),
            rollback: Duration::from_secs(1),
        }
    }
}

impl Deadlines {
    /// Whether a barrier poll starting at `start` still has 50 ms before `deadline`.
    pub(crate) fn may_poll(&self, start: Instant, deadline: Instant) -> bool {
        start + self.barrier_last_poll <= deadline
    }
}

/// Absolute instants derived once from the body-completion instant. A later
/// primary `received_at` never restarts them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Clock {
    pub begin_by: Instant,
    pub ack_by: Instant,
}

impl Clock {
    pub(crate) fn new(body_completed: Instant, deadlines: &Deadlines) -> Self {
        Self {
            begin_by: body_completed + deadlines.begin,
            ack_by: body_completed + deadlines.ack,
        }
    }

    /// BEGIN is allowed at exactly 2 s and refused after.
    pub(crate) fn may_begin(&self, now: Instant) -> bool {
        now <= self.begin_by
    }

    /// Pre-COMMIT statements end at the earlier of the transaction and ACK bounds.
    pub(crate) fn transaction_by(&self, began: Instant, deadlines: &Deadlines) -> Instant {
        (began + deadlines.transaction).min(self.ack_by)
    }

    /// No-insert barrier ends at the earlier of its own bound and the ACK bound.
    pub(crate) fn barrier_by(&self, sampled: Instant, deadlines: &Deadlines) -> Instant {
        (sampled + deadlines.barrier).min(self.ack_by)
    }

    /// ACK is refused from 25 s on.
    pub(crate) fn may_ack(&self, now: Instant) -> bool {
        now < self.ack_by
    }
}

#[cfg(test)]
mod tests {
    use super::{Clock, Deadlines};
    use std::time::Duration;
    use tokio::time::Instant;

    #[test]
    fn production_values_are_exact() {
        let d = Deadlines::PRODUCTION;
        assert_eq!(d.begin, Duration::from_secs(2));
        assert_eq!(d.ack, Duration::from_secs(25));
        assert_eq!(d.transaction, Duration::from_secs(8));
        assert_eq!(d.barrier, Duration::from_secs(2));
        assert_eq!(d.barrier_poll, Duration::from_millis(5));
        assert_eq!(d.rollback, Duration::from_secs(1));
        assert_eq!(d.barrier_last_poll, Duration::from_millis(50));
    }

    #[test]
    fn begin_allowed_at_two_seconds_refused_after() {
        let body = Instant::now();
        let clock = Clock::new(body, &Deadlines::PRODUCTION);
        assert!(clock.may_begin(body + Duration::from_secs(2)));
        assert!(!clock.may_begin(body + Duration::from_secs(2) + Duration::from_nanos(1)));
    }

    #[test]
    fn ack_refused_from_twenty_five_seconds() {
        let body = Instant::now();
        let clock = Clock::new(body, &Deadlines::PRODUCTION);
        assert!(clock.may_ack(body + Duration::from_secs(25) - Duration::from_nanos(1)));
        assert!(!clock.may_ack(body + Duration::from_secs(25)));
    }

    #[test]
    fn statement_bounds_never_pass_the_ack_deadline() {
        let body = Instant::now();
        let d = Deadlines::PRODUCTION;
        let clock = Clock::new(body, &d);
        let began = body + Duration::from_secs(1);
        assert_eq!(
            clock.transaction_by(began, &d),
            began + Duration::from_secs(8)
        );
        let sampled = body + Duration::from_secs(24);
        assert_eq!(
            clock.barrier_by(sampled, &d),
            body + Duration::from_secs(25)
        );
        assert_eq!(clock.barrier_by(body, &d), body + Duration::from_secs(2));
    }

    #[test]
    fn barrier_polls_only_with_fifty_milliseconds_left() {
        let d = Deadlines::PRODUCTION;
        let deadline = Instant::now() + Duration::from_secs(2);
        assert!(d.may_poll(deadline - Duration::from_millis(50), deadline));
        assert!(!d.may_poll(deadline - Duration::from_millis(49), deadline));
        assert!(!d.may_poll(deadline, deadline));
    }
}

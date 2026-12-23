//! The detector's loose index walk over organizations, under a scan budget.
use super::error::ReportingError;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

/// Budget of one detector walk, checked before every walk statement after
/// the first.
///
/// A page is up to 64 walk statements plus the snapshot, each bounded only by
/// the session's 10 s `statement_timeout`; a slow but healthy journal would
/// otherwise reach the runner's 30 s reporting bound, cost the leadership and
/// restart the detector with the same page size. Past the budget the walk
/// stops with what it has, and the next page is halved. The first statement
/// always runs, so even a one-organization page advances the cursor.
///
/// Worst case on a healthy stream: the walk ends within the budget plus one
/// statement (15 s), the snapshot takes one more (10 s), and delivery 2 s.
/// The mirror's journal snapshot never runs in the same step (see `QuotaRows`).
pub(super) const SCAN_BOUND: Duration = Duration::from_secs(5);
const STATEMENT_BOUND: Duration = Duration::from_secs(10);
const _: () = assert!(
    SCAN_BOUND.as_secs() + 2 * STATEMENT_BOUND.as_secs() + super::anomaly::DELIVERY_BOUND.as_secs()
        < super::runner::STEP_BOUND.as_secs()
);
// A mirror tick: key delivery, the mirror's two journal statements and its CP bound.
const _: () = assert!(
    super::anomaly::DELIVERY_BOUND.as_secs()
        + 2 * STATEMENT_BOUND.as_secs()
        + super::mirror::CP_BOUND.as_secs()
        < super::runner::STEP_BOUND.as_secs()
);

/// Organizations of one page and why the walk stopped.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Walked {
    pub organizations: Vec<Uuid>,
    /// No organization follows the last one: the hour's scan is complete.
    pub complete: bool,
    /// The budget cut the walk short; the next page is halved.
    pub out_of_budget: bool,
}

pub(super) trait Organizations {
    /// The first organization with quota rows after `previous`, if any.
    async fn after(&mut self, previous: Option<Uuid>) -> Result<Option<Uuid>, ReportingError>;
}

/// Up to `size` organizations after `after`, fewer once the budget is spent.
pub(super) async fn walk(
    source: &mut impl Organizations,
    after: Option<Uuid>,
    size: usize,
    deadline: Instant,
) -> Result<Walked, ReportingError> {
    let mut organizations = Vec::with_capacity(size);
    let mut cursor = after;
    while organizations.len() < size {
        if !organizations.is_empty() && Instant::now() >= deadline {
            break;
        }
        let Some(organization) = source.after(cursor).await? else {
            return Ok(Walked {
                organizations,
                complete: true,
                out_of_budget: Instant::now() >= deadline,
            });
        };
        organizations.push(organization);
        cursor = Some(organization);
    }
    Ok(Walked {
        organizations,
        complete: false,
        out_of_budget: Instant::now() >= deadline,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every statement takes `delay`; organizations are 1, 2, ..., `last`.
    struct Slow {
        delay: Duration,
        calls: usize,
        last: u128,
    }
    impl Organizations for Slow {
        async fn after(&mut self, previous: Option<Uuid>) -> Result<Option<Uuid>, ReportingError> {
            self.calls += 1;
            tokio::time::sleep(self.delay).await;
            let next = previous.map_or(0, |previous| previous.as_u128()) + 1;
            Ok((next <= self.last).then(|| Uuid::from_u128(next)))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn slow_walk_stops_at_the_budget_with_a_partial_page() {
        let mut source = Slow {
            delay: Duration::from_secs(1),
            calls: 0,
            last: 100,
        };
        let start = Instant::now();
        let walked = walk(&mut source, None, 64, start + SCAN_BOUND)
            .await
            .unwrap();
        assert_eq!(walked.organizations, ids(1..=5));
        assert!(walked.out_of_budget && !walked.complete);
        assert_eq!(source.calls, 5, "no statement starts past the budget");
        assert_eq!(start.elapsed(), SCAN_BOUND);
    }

    #[tokio::test(start_paused = true)]
    async fn one_statement_slower_than_the_budget_still_advances_the_cursor() {
        let mut source = Slow {
            delay: Duration::from_secs(6),
            calls: 0,
            last: 100,
        };
        let start = Instant::now();
        let mut after = None;
        for expected in 1..=3 {
            let walked = walk(&mut source, after, 1, Instant::now() + SCAN_BOUND)
                .await
                .unwrap();
            assert_eq!(walked.organizations, ids(expected..=expected));
            after = walked.organizations.last().copied();
        }
        assert_eq!(start.elapsed(), Duration::from_secs(18));
    }

    #[tokio::test(start_paused = true)]
    async fn walk_reports_full_and_complete_pages() {
        let mut source = Slow {
            delay: Duration::from_millis(50),
            calls: 0,
            last: 13,
        };
        let deadline = Instant::now() + SCAN_BOUND;
        let full = walk(&mut source, Some(Uuid::from_u128(9)), 2, deadline)
            .await
            .unwrap();
        assert_eq!(
            full,
            Walked {
                organizations: ids(10..=11),
                complete: false,
                out_of_budget: false,
            }
        );
        let last = walk(&mut source, Some(Uuid::from_u128(11)), 4, deadline)
            .await
            .unwrap();
        assert_eq!(
            last,
            Walked {
                organizations: ids(12..=13),
                complete: true,
                out_of_budget: false,
            }
        );
    }

    fn ids(range: std::ops::RangeInclusive<u128>) -> Vec<Uuid> {
        range.map(Uuid::from_u128).collect()
    }
}

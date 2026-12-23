//! Governor is used only for the global service ceiling. Its state is seeded
//! from event debt at each check, allowing live resizing without a fresh burst.
use super::{bucket::Bucket, nominal};
use governor::{
    Quota, RateLimiter,
    clock::FakeRelativeClock,
    nanos::Nanos,
    state::{NotKeyed, StateStore},
};
use std::{cell::Cell, num::NonZeroU32, time::Duration};
use tokio::time::Instant;

struct Debt(Cell<Option<Nanos>>);
impl StateStore for Debt {
    type Key = NotKeyed;
    fn measure_and_replace<T, F, E>(&self, _: &NotKeyed, evaluate: F) -> Result<T, E>
    where
        F: Fn(Option<Nanos>) -> Result<(T, Nanos), E>,
    {
        let (result, state) = evaluate(self.0.get())?;
        self.0.set(Some(state));
        Ok(result)
    }
}

pub(super) fn check(
    bucket: &Bucket,
    count: usize,
    n_live: Option<u64>,
    now: Instant,
) -> Option<Bucket> {
    let next = bucket.resized(nominal::global(n_live), now);
    let period = Duration::from_secs_f64(1.0 / next.limit.rate);
    let burst = NonZeroU32::new(next.limit.capacity.floor() as u32)?;
    let quota = Quota::with_period(period)?.allow_burst(burst);
    let tat = Duration::from_secs_f64(next.debt * period.as_secs_f64());
    let limiter: RateLimiter<NotKeyed, _, _, governor::middleware::NoOpMiddleware<Nanos>> =
        RateLimiter::new(
            quota,
            Debt(Cell::new(Some(tat.into()))),
            FakeRelativeClock::default(),
        );
    let count = NonZeroU32::new(u32::try_from(count).ok()?)?;
    limiter.check_n(count).ok()?.ok()?;
    Some(next.debit(count.get() as usize))
}

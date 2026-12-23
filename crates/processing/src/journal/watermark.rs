//! `processed_until = T_k − 31 s` once a later horizon covers `X_k` (ADR-0001 §8).

use chrono::{DateTime, Duration, Utc};
use std::collections::VecDeque;
use std::time::Duration as StdDuration;

use crate::batch::WATERMARK_LAG;

const RING_CAPACITY: usize = 256;
const RING_SPAN: StdDuration = StdDuration::from_secs(200);

#[derive(Debug, Clone, Default)]
pub struct WatermarkRing {
    pairs: VecDeque<(DateTime<Utc>, u64)>,
}

impl WatermarkRing {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record `(T_k, X_k)` and compute `processed_until` for the current horizon.
    ///
    /// When some past cycle `j` has `X_j ≤ h`, use the newest such `T_j − 31 s`.
    /// Until the ring has a qualifying pair, keep the previous watermark (caller
    /// supplies it) — never invent a floor above the covered horizon.
    pub fn observe(
        &mut self,
        t_k: DateTime<Utc>,
        xmax: u64,
        horizon: u64,
        previous: Option<DateTime<Utc>>,
    ) -> DateTime<Utc> {
        if self.pairs.back().is_some_and(|(at, _)| *at > t_k) {
            self.pairs.clear();
        }
        self.pairs.push_back((t_k, xmax));
        let span = Duration::from_std(RING_SPAN).unwrap_or(Duration::MAX);
        let lag = Duration::from_std(WATERMARK_LAG).unwrap_or(Duration::seconds(31));
        while self.pairs.len() > RING_CAPACITY
            || self.pairs.front().is_some_and(|(at, _)| t_k - *at > span)
        {
            self.pairs.pop_front();
        }
        let covered_t = self
            .pairs
            .iter()
            .filter(|(_, x)| *x <= horizon)
            .map(|(at, _)| *at)
            .max();
        match covered_t {
            Some(t) => t - lag,
            None => previous.unwrap_or_else(|| t_k - lag),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_800_000_000 + secs, 0).unwrap()
    }

    #[test]
    fn watermark_is_tk_minus_31_when_horizon_covers_xk() {
        let mut ring = WatermarkRing::new();
        let first = ring.observe(at(0), 100, 100, None);
        assert_eq!(first, at(0) - Duration::seconds(31));
        let second = ring.observe(at(5), 120, 120, Some(first));
        assert_eq!(second, at(5) - Duration::seconds(31));
    }

    #[test]
    fn held_xid_keeps_earlier_floor() {
        let mut ring = WatermarkRing::new();
        let first = ring.observe(at(0), 100, 100, None);
        // xmax grew but h still 100: covered T is still the first pair.
        let stuck = ring.observe(at(5), 120, 100, Some(first));
        assert_eq!(stuck, at(0) - Duration::seconds(31));
    }
}

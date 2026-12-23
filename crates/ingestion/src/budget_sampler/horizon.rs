//! Horizon lag (2-01 S6, D2): `horizon_lag_ms = max(lag_ring, lag_rows)`.
//!
//! * `lag_ring`: pairs `(T_j, X_j)` of recent cycles (`T_j` primary
//!   `clock_timestamp()` before snapshot j, `X_j = pg_snapshot_xmax`). With
//!   `h` of cycle k, `lag = T_k − max{T_j : X_j ≤ h}`: every xid ≥ X_j was
//!   issued after T_j, so all transactions started before T_j have finished.
//!   If no pair qualifies, the oldest kept pair gives a lower bound
//!   `T_k − T_oldest`; after a restart the ring holds only the current pair
//!   (lag 0), which D2 accepts. Catches a stalled horizon without traffic.
//! * `lag_rows`: `T_k − min(accepted_at)` of committed rows after the cursor
//!   the cycle did not read (txid ≥ h or past the cycle limit), 0 if none.
use chrono::{DateTime, Utc};
use std::collections::VecDeque;
use std::time::Duration;

/// Pairs older than this are dropped; ≥ 180 s keeps the 503-for-all bound
/// observable from the ring alone.
pub const RING_SPAN: Duration = Duration::from_secs(200);
/// Upper bound of kept pairs (one per cycle; 5 s cycles need 40).
pub const RING_CAPACITY: usize = 256;
/// Pairs closer than this to the newest kept pair replace it: back-to-back
/// catch-up cycles never push older pairs out by [`RING_CAPACITY`] (which
/// would shrink the lag). The newer pair has the larger `X`, so the replaced
/// pair only ever makes the lag larger (the safe side), by less than this.
pub const RING_SPACING: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, Default)]
pub struct HorizonRing {
    pairs: VecDeque<(DateTime<Utc>, u64)>,
}

impl HorizonRing {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the cycle pair `(T_k, X_k)` and returns `lag_ring` in ms for
    /// its horizon `h`. Pairs older than [`RING_SPAN`] are dropped after the
    /// computation, so the lower bound never shrinks below the span.
    pub fn observe(&mut self, observed_at: DateTime<Utc>, xmax: u64, horizon: u64) -> i64 {
        if self.pairs.back().is_some_and(|(at, _)| *at > observed_at) {
            // The primary clock stepped back: older pairs no longer order with T_k.
            self.pairs.clear();
        }
        let spacing = chrono::Duration::from_std(RING_SPACING).unwrap_or(chrono::Duration::MAX);
        if self.pairs.len() > 1
            && self
                .pairs
                .back()
                .is_some_and(|(at, _)| observed_at - *at < spacing)
        {
            // Never the only (oldest) pair: it is the lower bound of the lag.
            self.pairs.pop_back();
        }
        self.pairs.push_back((observed_at, xmax));
        let reference = self
            .pairs
            .iter()
            .filter(|(_, x)| *x <= horizon)
            .map(|(at, _)| *at)
            .max()
            .or_else(|| self.pairs.front().map(|(at, _)| *at))
            .unwrap_or(observed_at);
        let lag = millis_between(reference, observed_at);
        let span = chrono::Duration::from_std(RING_SPAN).unwrap_or(chrono::Duration::MAX);
        while self.pairs.len() > RING_CAPACITY
            || self
                .pairs
                .front()
                .is_some_and(|(at, _)| observed_at - *at > span)
        {
            self.pairs.pop_front();
        }
        lag
    }

    pub fn len(&self) -> usize {
        self.pairs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }
}

/// `lag_rows` in ms: 0 without unread rows, never negative.
pub fn rows_lag(observed_at: DateTime<Utc>, oldest_unread: Option<DateTime<Utc>>) -> i64 {
    oldest_unread.map_or(0, |at| millis_between(at, observed_at))
}

/// `later − earlier` in ms, clamped to `0..=i64::MAX`.
fn millis_between(earlier: DateTime<Utc>, later: DateTime<Utc>) -> i64 {
    (later - earlier).num_milliseconds().max(0)
}

#[cfg(test)]
mod tests {
    use super::{HorizonRing, RING_CAPACITY, rows_lag};
    use chrono::{DateTime, Duration, TimeZone, Utc};

    fn at(seconds: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_800_000_000 + seconds, 0)
            .single()
            .expect("time")
    }

    #[test]
    fn moving_horizon_has_no_lag() {
        let mut ring = HorizonRing::new();
        for k in 0..10 {
            // h reaches the previous xmax every cycle; idle: h = X_k.
            let xmax = 100 + k * 10;
            assert_eq!(
                ring.observe(at(5 * i64::try_from(k).expect("k")), xmax, xmax),
                0
            );
        }
    }

    #[test]
    fn held_xid_grows_the_lag_and_a_restart_starts_at_zero() {
        let mut ring = HorizonRing::new();
        assert_eq!(
            ring.observe(at(0), 100, 100),
            0,
            "fresh ring: only the current pair"
        );
        // An xid 100 stays open: h stays 100 while xmax grows.
        assert_eq!(ring.observe(at(5), 120, 100), 5_000);
        assert_eq!(ring.observe(at(65), 140, 100), 65_000);
        assert_eq!(ring.observe(at(185), 160, 100), 185_000, "> 180 s");
        // Released: h passes every xmax, lag back to 0.
        assert_eq!(ring.observe(at(190), 170, 170), 0);
    }

    #[test]
    fn without_a_qualifying_pair_the_oldest_kept_pair_bounds_the_lag() {
        let mut ring = HorizonRing::new();
        ring.observe(at(0), 200, 150);
        assert_eq!(
            ring.observe(at(5), 210, 150),
            5_000,
            "lower bound from the oldest pair"
        );
        for k in 2..60 {
            ring.observe(at(5 * k), 300 + u64::try_from(k).expect("k"), 150);
        }
        // Pairs beyond 200 s were dropped; the bound stays ≥ 200 s > 180 s.
        let lag = ring.observe(at(300), 400, 150);
        assert!(lag >= 200_000, "{lag}");
        assert!(ring.len() <= RING_CAPACITY);
    }

    #[test]
    fn back_to_back_catch_up_cycles_never_evict_the_lower_bound() {
        let mut ring = HorizonRing::new();
        ring.observe(at(0), 100, 100);
        // An xid 100 stays open; 1000 catch-up cycles within 10 ms each.
        let start = at(5);
        for k in 0..1_000_i64 {
            let lag = ring.observe(
                start + Duration::milliseconds(10 * k),
                200 + u64::try_from(k).expect("k"),
                100,
            );
            assert!(lag >= 5_000, "lag never below the first pair: {lag}");
        }
        assert!(ring.len() <= 3, "{} pairs", ring.len());
        assert_eq!(ring.observe(at(200), 5_000, 100), 200_000);
    }

    #[test]
    fn a_clock_step_back_clears_the_ring() {
        let mut ring = HorizonRing::new();
        ring.observe(at(100), 10, 5);
        assert_eq!(ring.observe(at(50), 20, 5), 0);
        assert_eq!(ring.len(), 1);
    }

    #[test]
    fn unread_rows_lag_is_measured_from_their_oldest_accepted_at() {
        assert_eq!(rows_lag(at(100), None), 0);
        assert_eq!(rows_lag(at(100), Some(at(40))), 60_000);
        assert_eq!(
            rows_lag(at(100), Some(at(100) + Duration::seconds(3))),
            0,
            "future: 0"
        );
    }
}

//! Gauges of the guard (4-08 D-4, D-5), read through the binary's loopback
//! `/metrics`. Every value comes from what the guard already reads or
//! writes: its heartbeat, the observed `synchronous_standby_names` and the
//! last `durability_log` row of reconciliation and its own appends.
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Wall-clock time of the last `guard_disk` heartbeat the guard wrote.
pub const HEARTBEAT: &str = "journal_guard_heartbeat_timestamp_seconds";
/// How long the observed `synchronous_standby_names` has been `''`.
pub const STANDBY_NAMES_EMPTY: &str = "journal_guard_sync_standby_empty_seconds";
/// 1 while the last `durability_log` row is an open degradation.
pub const DEGRADED: &str = "journal_guard_degraded";
/// `at` of that degraded row; 0 when none is open.
pub const DEGRADED_SINCE: &str = "journal_guard_degraded_since_timestamp_seconds";

pub const ALL: [&str; 4] = [HEARTBEAT, STANDBY_NAMES_EMPTY, DEGRADED, DEGRADED_SINCE];

/// `# HELP` text of each gauge in [`ALL`] order. The textfile of every slot
/// carries these exact lines: node_exporter refuses two files that describe
/// one metric differently.
pub const HELP: [&str; 4] = [
    "Wall-clock time of the last journal guard_disk heartbeat the guard wrote.",
    "Seconds synchronous_standby_names has been empty.",
    "1 while the last durability_log row is an open degradation.",
    "Wall-clock time of the open degradation row, 0 when none is open.",
];

/// Last value of each gauge in [`ALL`] order (f64 bits). The same values go
/// to `/metrics` through the recorder and to the metrics textfile, which has
/// no recorder to read them from.
static LAST: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

fn remember(index: usize, value: f64) {
    LAST[index].store(value.to_bits(), Ordering::Relaxed);
}

/// Current values in [`ALL`] order.
pub fn snapshot() -> [f64; 4] {
    std::array::from_fn(|index| f64::from_bits(LAST[index].load(Ordering::Relaxed)))
}

/// Every series exists from the start: a scrape before the first primary
/// tick reads 0, and "no heartbeat yet" is an old heartbeat.
pub fn zero() {
    set_heartbeat(0.0);
    set_standby_names_empty(0.0);
    set_degraded(0.0, 0.0);
}

pub fn heartbeat_written() {
    set_heartbeat(unix_seconds(SystemTime::now()));
}

pub fn standby_names_empty(for_how_long: Duration) {
    set_standby_names_empty(for_how_long.as_secs_f64());
}

/// An open degradation whose row was written `age` ago.
pub fn degraded(age: Duration) {
    let since = SystemTime::now().checked_sub(age).unwrap_or(UNIX_EPOCH);
    set_degraded(1.0, unix_seconds(since));
}

/// The last row is synchronous (or this guard publishes none: a standby).
pub fn synchronous() {
    set_degraded(0.0, 0.0);
}

// One macro call per name: the alert-metrics scan accepts only literal or
// const names in the macro (4-08 D-3).
fn set_heartbeat(value: f64) {
    remember(0, value);
    metrics::gauge!(HEARTBEAT).set(value);
}

fn set_standby_names_empty(value: f64) {
    remember(1, value);
    metrics::gauge!(STANDBY_NAMES_EMPTY).set(value);
}

fn set_degraded(flag: f64, since: f64) {
    remember(2, flag);
    metrics::gauge!(DEGRADED).set(flag);
    remember(3, since);
    metrics::gauge!(DEGRADED_SINCE).set(since);
}

fn unix_seconds(at: SystemTime) -> f64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0.0, |since| since.as_secs_f64())
}

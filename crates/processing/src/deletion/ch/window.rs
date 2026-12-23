//! Maintenance windows (ADR-0007 п. 8): night 01:00–03:00 UTC, strictly
//! before the 03:30 backup, and day 10:00–12:00 UTC. New batches go out only
//! inside a window; mutations already running are left to finish after it.
use chrono::{DateTime, NaiveDate, Timelike, Utc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Slot {
    Night,
    Day,
}

/// One window: a partition is rewritten at most once per window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Window {
    pub date: NaiveDate,
    pub slot: Slot,
}

impl Window {
    /// The window `now` falls in, if any.
    pub fn at(now: DateTime<Utc>) -> Option<Self> {
        let slot = match now.hour() {
            1 | 2 => Slot::Night,
            10 | 11 => Slot::Day,
            _ => return None,
        };
        Some(Self {
            date: now.date_naive(),
            slot,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(hour: u32, minute: u32) -> Option<Window> {
        Window::at(Utc.with_ymd_and_hms(2026, 12, 16, hour, minute, 0).unwrap())
    }

    #[test]
    fn batches_go_out_only_inside_the_two_windows() {
        let night = at(1, 0).expect("night opens at 01:00");
        assert_eq!(night.slot, Slot::Night);
        assert_eq!(at(2, 59), Some(night));
        assert_eq!(at(3, 0), None, "nothing new at 03:00, before the backup");
        assert_eq!(at(0, 59), None);
        assert_eq!(at(10, 0).map(|window| window.slot), Some(Slot::Day));
        assert_eq!(at(11, 59).map(|window| window.slot), Some(Slot::Day));
        assert_eq!(at(12, 0), None);
        assert_ne!(at(1, 30), at(10, 30), "two windows a day");
    }
}

//! An error loop must not spend the whole event quota.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Reports of one fingerprint per [`WINDOW`], per process.
pub(super) const MAX_EVENTS_PER_WINDOW: u32 = 5;
pub(super) const WINDOW: Duration = Duration::from_secs(60 * 60);
/// Messages, codes and locations are static, so this is far above the real
/// number; it only keeps the map bounded.
pub(super) const MAX_TRACKED_FINGERPRINTS: usize = 256;
/// Reports of all fingerprints together per [`WINDOW`], per process: many
/// different errors at once must not spend the quota either.
pub(super) const MAX_EVENTS_PER_HOUR: u32 = 200;

#[derive(Debug, Default)]
pub(super) struct Throttle {
    windows: HashMap<[String; 3], Window>,
    total: Option<Window>,
}

#[derive(Debug, Clone, Copy)]
struct Window {
    started: Instant,
    sent: u32,
}

impl Window {
    fn starting(now: Instant) -> Self {
        Self {
            started: now,
            sent: 0,
        }
    }

    fn is_open(self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) < WINDOW
    }
}

impl Throttle {
    pub(super) fn allow(&mut self, fingerprint: [String; 3], now: Instant) -> bool {
        let total = self
            .total
            .filter(|window| window.is_open(now))
            .unwrap_or_else(|| Window::starting(now));
        if total.sent >= MAX_EVENTS_PER_HOUR || !self.allow_fingerprint(fingerprint, now) {
            return false;
        }
        self.total = Some(Window {
            sent: total.sent + 1,
            ..total
        });
        true
    }

    fn allow_fingerprint(&mut self, fingerprint: [String; 3], now: Instant) -> bool {
        if self.windows.len() >= MAX_TRACKED_FINGERPRINTS
            && !self.windows.contains_key(&fingerprint)
        {
            self.windows.retain(|_, window| window.is_open(now));
            if self.windows.len() >= MAX_TRACKED_FINGERPRINTS {
                return false;
            }
        }
        let window = self
            .windows
            .entry(fingerprint)
            .or_insert_with(|| Window::starting(now));
        if !window.is_open(now) {
            *window = Window::starting(now);
        }
        if window.sent >= MAX_EVENTS_PER_WINDOW {
            return false;
        }
        window.sent += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> [String; 3] {
        [name.to_owned(), String::new(), String::new()]
    }

    #[test]
    fn one_fingerprint_is_capped_until_its_window_ends() {
        let mut throttle = Throttle::default();
        let start = Instant::now();
        let sent = (0..1000)
            .filter(|_| throttle.allow(key("loop"), start))
            .count();
        assert_eq!(sent, MAX_EVENTS_PER_WINDOW as usize);
        assert!(throttle.allow(key("other"), start));
        assert!(throttle.allow(key("loop"), start + WINDOW));
    }

    #[test]
    fn all_fingerprints_together_are_capped_until_the_hour_ends() {
        let mut throttle = Throttle::default();
        let start = Instant::now();
        let sent = (0..MAX_EVENTS_PER_HOUR + 50)
            .filter(|index| throttle.allow(key(&index.to_string()), start))
            .count();
        assert_eq!(sent, MAX_EVENTS_PER_HOUR as usize);
        assert!(!throttle.allow(key("late"), start + WINDOW - Duration::from_secs(1)));
        assert!(throttle.allow(key("late"), start + WINDOW));
    }

    #[test]
    fn the_number_of_tracked_fingerprints_is_bounded() {
        let mut throttle = Throttle::default();
        let start = Instant::now();
        // The hourly ceiling is below the map's bound: fill it across two hours
        // whose fingerprint windows overlap.
        assert!(throttle.allow(key("first"), start));
        let late = start + WINDOW - Duration::from_secs(1);
        for index in 1..MAX_EVENTS_PER_HOUR {
            assert!(throttle.allow(key(&index.to_string()), late));
        }
        let next_hour = start + WINDOW;
        let room = MAX_TRACKED_FINGERPRINTS - throttle.windows.len();
        for index in 0..room {
            assert!(throttle.allow(key(&format!("new {index}")), next_hour));
        }
        assert_eq!(throttle.windows.len(), MAX_TRACKED_FINGERPRINTS);
        // Only the closed window of "first" makes room, for one more.
        assert!(throttle.allow(key("one more"), next_hour));
        assert!(!throttle.allow(key("too many"), next_hour));
        assert_eq!(throttle.windows.len(), MAX_TRACKED_FINGERPRINTS);
    }
}

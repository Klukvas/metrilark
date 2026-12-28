//! An error loop must not spend the whole event quota.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Reports of one fingerprint per [`WINDOW`], per process.
pub(super) const MAX_EVENTS_PER_WINDOW: u32 = 5;
pub(super) const WINDOW: Duration = Duration::from_secs(60 * 60);
/// Messages, codes and locations are static, so this is far above the real
/// number; it only keeps the map bounded.
pub(super) const MAX_TRACKED_FINGERPRINTS: usize = 256;

#[derive(Debug, Default)]
pub(super) struct Throttle {
    windows: HashMap<[String; 3], Window>,
}

#[derive(Debug)]
struct Window {
    started: Instant,
    sent: u32,
}

impl Throttle {
    pub(super) fn allow(&mut self, fingerprint: [String; 3], now: Instant) -> bool {
        let open = |window: &Window| now.saturating_duration_since(window.started) < WINDOW;
        if self.windows.len() >= MAX_TRACKED_FINGERPRINTS
            && !self.windows.contains_key(&fingerprint)
        {
            self.windows.retain(|_, window| open(window));
            if self.windows.len() >= MAX_TRACKED_FINGERPRINTS {
                return false;
            }
        }
        let window = self.windows.entry(fingerprint).or_insert(Window {
            started: now,
            sent: 0,
        });
        if !open(window) {
            *window = Window {
                started: now,
                sent: 0,
            };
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
    fn the_number_of_tracked_fingerprints_is_bounded() {
        let mut throttle = Throttle::default();
        let start = Instant::now();
        for index in 0..MAX_TRACKED_FINGERPRINTS {
            assert!(throttle.allow(key(&index.to_string()), start));
        }
        assert!(!throttle.allow(key("one more"), start));
        assert_eq!(throttle.windows.len(), MAX_TRACKED_FINGERPRINTS);
        assert!(throttle.allow(key("one more"), start + WINDOW));
    }
}

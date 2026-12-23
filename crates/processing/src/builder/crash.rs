//! Injected day-builder crashes for the 3-07 end-to-end (ADR-0006
//! «Проверка» п. 5). Compiled only with `test-hooks` (G-26 /
//! `release-features`): a production build has nothing to arm.

use std::sync::{Mutex, OnceLock};

/// Where an armed crash stops [`super::replace_day`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplaceCrash {
    /// Scratch tables filled, nothing replaced.
    BeforeReplace,
    /// The first destination replaced, the others not.
    MidReplace,
    /// Every destination replaced, the scratch tables left behind.
    AfterReplace,
}

/// Arm one crash, or disarm with `None`. Returns the crash that was still
/// armed, that is, one that never fired.
pub fn arm(crash: Option<ReplaceCrash>) -> Option<ReplaceCrash> {
    std::mem::replace(&mut *armed().lock().expect("builder crash"), crash)
}

/// Fires, and disarms, when `point` is the armed crash.
pub(super) fn fires(point: ReplaceCrash) -> bool {
    take_at(&mut armed().lock().expect("builder crash"), point)
}

/// Empties `slot` when it holds `point`; whether it did.
fn take_at(slot: &mut Option<ReplaceCrash>, point: ReplaceCrash) -> bool {
    let fired = *slot == Some(point);
    if fired {
        *slot = None;
    }
    fired
}

fn armed() -> &'static Mutex<Option<ReplaceCrash>> {
    static ARMED: OnceLock<Mutex<Option<ReplaceCrash>>> = OnceLock::new();
    ARMED.get_or_init(|| Mutex::new(None))
}

#[cfg(test)]
mod tests {
    use super::*;

    // On a local slot, not the process-wide one: a test arming that one
    // would crash any `replace_day` running beside it in the same binary.
    #[test]
    fn an_armed_crash_fires_once_at_its_point_only() {
        let mut slot = Some(ReplaceCrash::MidReplace);
        assert!(!take_at(&mut slot, ReplaceCrash::BeforeReplace));
        assert!(take_at(&mut slot, ReplaceCrash::MidReplace));
        assert!(!take_at(&mut slot, ReplaceCrash::MidReplace));
        assert_eq!(slot, None);
    }
}

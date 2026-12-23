//! Injected ledger crashes for the 3-07 end-to-end: inside the transaction
//! that writes usage and the ledger cursor, and after its commit before the
//! journal mirror. Compiled only with `test-hooks` (G-26 /
//! `release-features`): a production build has nothing to arm.

use std::sync::{Mutex, OnceLock};

/// Where an armed crash stops [`crate::CyclePools::run_once`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerCrash {
    /// Usage and cursor written, the transaction not committed.
    BeforeCommit,
    /// The transaction committed, the journal mirror not written.
    AfterCommit,
}

/// Arm one crash, or disarm with `None`. Returns the crash that was still
/// armed, that is, one that never fired.
pub fn arm(crash: Option<LedgerCrash>) -> Option<LedgerCrash> {
    std::mem::replace(&mut *armed().lock().expect("ledger crash"), crash)
}

/// Fires, and disarms, when `point` is the armed crash.
pub(crate) fn fires(point: LedgerCrash) -> bool {
    let mut armed = armed().lock().expect("ledger crash");
    let fired = *armed == Some(point);
    if fired {
        *armed = None;
    }
    fired
}

fn armed() -> &'static Mutex<Option<LedgerCrash>> {
    static ARMED: OnceLock<Mutex<Option<LedgerCrash>>> = OnceLock::new();
    ARMED.get_or_init(|| Mutex::new(None))
}

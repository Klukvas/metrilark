//! R3: how far journal cleanup may go once forks exist (ADR-0001 §4а, §9).

use super::{JournalPos, RestorePositionError};

/// Cleanup may delete only rows at or below the lowest certified H of every
/// live fork. A bottom H (bootstrap, nothing processed) allows nothing; a
/// row above the bound, an S member or a pending row, is refused even when
/// another fork has processed it.
pub fn cleanup_allowed(
    highwaters: &[Option<JournalPos>],
    requested: JournalPos,
) -> Result<(), RestorePositionError> {
    let mut bound: Option<JournalPos> = None;
    for highwater in highwaters {
        let Some(h) = highwater else {
            return Err(RestorePositionError::CleanupBeyondBound);
        };
        bound = Some(bound.map_or(*h, |b| b.min(*h)));
    }
    match bound {
        Some(b) if requested <= b => Ok(()),
        _ => Err(RestorePositionError::CleanupBeyondBound),
    }
}

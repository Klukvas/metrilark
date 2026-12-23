//! R2 receiving: which raw rows keep their identity across a promote or a
//! restore (ADR-0001 §4а). Membership above C comes only from the exact
//! post-promotion S; H never moves down.

use super::{JournalPos, RestorePositionError, VerifiedCut};

/// The recorded processing highwater survives a dropped partition, a
/// restored journal or a CAS below it: a lower observation is a regression,
/// not a new H.
pub fn monotone_highwater(
    recorded: JournalPos,
    observed: JournalPos,
) -> Result<JournalPos, RestorePositionError> {
    if observed < recorded {
        Err(RestorePositionError::HighwaterRegressed)
    } else {
        Ok(observed)
    }
}

/// What happens to one raw row of a consumer after the cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawFate {
    /// At or below C (even when journal retention already dropped the row),
    /// or an exact member of S.
    Keep,
    /// Above C and outside the complete S: the lost tail.
    LostTail,
}

pub fn raw_fate(cut: &VerifiedCut, position: JournalPos) -> RawFate {
    let frozen = cut.cut();
    if position <= frozen.certified || frozen.suffix.binary_search(&position).is_ok() {
        RawFate::Keep
    } else {
        RawFate::LostTail
    }
}

/// Every position received above C must be in S: an S captured before the
/// promotion closed its writers misses them and is refused.
pub fn suffix_covers_received(
    cut: &VerifiedCut,
    received: &[JournalPos],
) -> Result<(), RestorePositionError> {
    let frozen = cut.cut();
    let missing = received
        .iter()
        .any(|p| *p > frozen.certified && frozen.suffix.binary_search(p).is_err());
    if missing {
        Err(RestorePositionError::SuffixMismatch)
    } else {
        Ok(())
    }
}

/// What one ancestry edge proves about rows in flight at the fork.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeExposure {
    /// Exact exposure and no-loss proof for this edge.
    ExactNoLoss,
    /// The parent is dead; that alone proves nothing about exposure.
    DeadParentOnly,
    Unknown,
}

/// Replaying the identity of a row that was in progress before the fork
/// (old 100 next to committed 110) needs an exact no-loss proof on every
/// edge; otherwise the restore is INCOMPLETE and raw and usage stay as they
/// are. The verified cut is required too: the edge proofs bind to its
/// complete H and S.
pub fn identity_replay_allowed(
    _cut: &VerifiedCut,
    edges: &[EdgeExposure],
) -> Result<(), RestorePositionError> {
    if !edges.is_empty() && edges.iter().all(|edge| *edge == EdgeExposure::ExactNoLoss) {
        Ok(())
    } else {
        Err(RestorePositionError::ExposureUnproven)
    }
}

//! Piecewise rebase of one consumer and the worker `min` (ADR-0001 §4а,
//! ADR-0006 §10): each consumer is normalized on its own first.

use super::{ConsumerCursor, FrozenCutView, JournalPos, NormalizedCursor, RestorePositionError};

/// Rebase one consumer against an immutable frozen cut.
///
/// - `p ≤ C` → keep `p` (never forced-advance to C)
/// - `p > C` → `max(C, greatest S ≤ p)`: a lost tail above every S member
///   does not invent membership, and nothing is clamped to C
/// - foreign / sibling / unbound origin → CLOSED before any numeric compare
pub fn rebase_position(
    source: &ConsumerCursor,
    cut: &FrozenCutView,
) -> Result<NormalizedCursor, RestorePositionError> {
    if source.origin != cut.parent {
        return Err(RestorePositionError::OriginClosed);
    }
    let Some(p) = source.position else {
        return Ok(NormalizedCursor {
            origin: cut.child,
            position: None,
            skip_time_pruning: false,
        });
    };
    let result = if p <= cut.certified {
        p
    } else {
        cut.suffix
            .iter()
            .copied()
            .filter(|s| *s <= p)
            .fold(cut.certified, JournalPos::max)
    };
    let skip_time_pruning = result == p && !source.accepted_at_present;
    Ok(NormalizedCursor {
        origin: cut.child,
        position: Some(result),
        skip_time_pruning,
    })
}

/// Negative control: advancing a cursor that already sits at/below C.
pub fn refuse_forced_advance_below_c(
    source: &ConsumerCursor,
    cut: &FrozenCutView,
) -> Result<(), RestorePositionError> {
    let normalized = rebase_position(source, cut)?;
    if let (Some(p), Some(n)) = (source.position, normalized.position)
        && p <= cut.certified
        && n != p
    {
        return Err(RestorePositionError::ForcedAdvance);
    }
    Ok(())
}

/// `restore_floor` without processed ancestry receipts is not a certificate.
pub fn restore_floor_requires_processed_ancestry(
    has_processed_ancestry_receipts: bool,
) -> Result<(), RestorePositionError> {
    if has_processed_ancestry_receipts {
        Ok(())
    } else {
        Err(RestorePositionError::RestoreFloorNotCertificate)
    }
}

/// `min` of independently normalized CH and ledger positions (worker start).
pub fn worker_min(
    clickhouse: &NormalizedCursor,
    ledger: &NormalizedCursor,
) -> Result<Option<JournalPos>, RestorePositionError> {
    if clickhouse.origin != ledger.origin {
        return Err(RestorePositionError::OriginClosed);
    }
    min_position(&[clickhouse.position, ledger.position])
}

/// Refuse taking `min` of raw consumer cursors before rebase (E7 negative).
pub fn min_raw_before_normalization(
    _clickhouse: &ConsumerCursor,
    _ledger: &ConsumerCursor,
) -> Result<Option<JournalPos>, RestorePositionError> {
    Err(RestorePositionError::MinBeforeNormalization)
}

/// Independently normalize CH and ledger, then `min`.
pub fn normalize_then_worker_min(
    clickhouse: &ConsumerCursor,
    ledger: &ConsumerCursor,
    cut: &FrozenCutView,
) -> Result<(NormalizedCursor, NormalizedCursor, Option<JournalPos>), RestorePositionError> {
    let ch = rebase_position(clickhouse, cut)?;
    let led = rebase_position(ledger, cut)?;
    let worker = worker_min(&ch, &led)?;
    Ok((ch, led, worker))
}

fn min_position(
    positions: &[Option<JournalPos>],
) -> Result<Option<JournalPos>, RestorePositionError> {
    if positions.is_empty() {
        return Err(RestorePositionError::EmptyMin);
    }
    if positions.iter().any(Option::is_none) {
        return Ok(None);
    }
    Ok(positions.iter().copied().min().flatten())
}

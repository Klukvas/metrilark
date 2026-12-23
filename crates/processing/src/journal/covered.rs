//! Replay below the processing highwater (ADR-0001 l. 276, 4-07 S18, the
//! 3-07 S9 handoff K-10). After a restore rolls the cursor back — an unclean
//! ClickHouse rolled to its checkpoint, or a full replay from the start — the
//! records up to the covered cut were already exposed and counted once. They
//! are written to ClickHouse again (idempotent under `FINAL`) and committed
//! as `already_covered`: zero rows, no MIN, no byte delta, no floor or cut
//! advance. A packet never straddles the cut, so the first record after it
//! opens an ordinary `advancing` cycle from exactly that cut.

use crate::journal::read::{LoadedEvent, SnapshotMeta};

/// The covered cut, only on the verified same branch: the highwater and its
/// exposure belong to the active activation and the cut is a position.
pub(crate) fn covered_cut(snap: &SnapshotMeta) -> Option<(u64, i64)> {
    if snap.highwater.origin != snap.meta {
        return None;
    }
    let cut = (snap.highwater.exposure_txid?, snap.highwater.exposure_seq?);
    let on_cut = snap.highwater.txid == Some(cut.0) && snap.highwater.seq == Some(cut.1);
    on_cut.then_some(cut)
}

fn position(event: &LoadedEvent) -> (u64, i64) {
    (event.journal_txid, event.journal_seq)
}

/// True when the record lies at or below the covered cut.
pub(crate) fn is_covered(snap: &SnapshotMeta, event: &LoadedEvent) -> bool {
    covered_cut(snap).is_some_and(|cut| position(event) <= cut)
}

/// The packet up to the cut when it starts below it; otherwise unchanged.
pub(crate) fn split_at_cut<'a>(
    snap: &SnapshotMeta,
    events: &'a [LoadedEvent],
) -> &'a [LoadedEvent] {
    let Some(cut) = covered_cut(snap) else {
        return events;
    };
    let covered = events
        .iter()
        .take_while(|event| position(event) <= cut)
        .count();
    if covered == 0 {
        events
    } else {
        &events[..covered]
    }
}

#[cfg(test)]
#[path = "covered_tests.rs"]
mod tests;

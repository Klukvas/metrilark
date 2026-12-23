//! The restore matrix (4-07 backlog «Матрица restore», ADR-0001 §4а, §8):
//! which of three cases the journal is in decides whether the allocator
//! moves the epoch and whether admission may ever open.
//!
//! 1. Live journal, CP restored by PITR or a base copy: the journal writer is
//!    the one its host record names active; the allocator epoch does not
//!    change and the ledger rebases within the same activation (step 7).
//! 2. A proven eligible survivor (PGDATA or witness): a staged fenced handoff
//!    to e+1 through the shared core, only with an exhaustive exposure and
//!    no-loss proof of every edge; admission after the final seed (after
//!    step 9/10, before 11).
//! 3. Every current lineage lost, only stale copies, or a local certificate
//!    without current PostgreSQL proof: restore INCOMPLETE, admission CLOSED.
//!    `ledger_restore_gap` records the loss; it never bootstraps e1.

use super::allocator::{Meta, Phase};
use super::host_record::{HostRecord, State};
use uuid::Uuid;

/// The journal writer that answered, with its own host record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveJournal {
    pub meta: Meta,
    pub record: HostRecord,
}

/// A surviving candidate volume and what is proven about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Survivor {
    pub record: HostRecord,
    /// Exhaustive exposure and no-loss proof of every edge (ADR-0001 §4а).
    pub exposure_proven: bool,
}

/// What the restore found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatrixInput {
    pub dataset: Uuid,
    /// The newest activation the lineage and the control plane agree on.
    pub known_activation: Uuid,
    pub live: Option<LiveJournal>,
    pub survivor: Option<Survivor>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreCase {
    /// Case 1: same activation, allocator epoch unchanged.
    LiveJournal,
    /// Case 2: staged fenced handoff to e+1.
    StagedHandoff,
    /// Case 3: no proven current lineage.
    Incomplete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// Step 11 after the ledger restore and the verified seed marker.
    AfterSeed,
    /// Never in this restore: the outcome is INCOMPLETE.
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatrixDecision {
    pub case: RestoreCase,
    pub epoch_changes: bool,
    pub admission: Admission,
    /// Why case 3 was chosen; `None` otherwise.
    pub reason: Option<&'static str>,
}

/// Classifies the restore. A live writer wins over a survivor: no handoff
/// is needed while the current activation answers.
pub fn classify(input: &MatrixInput) -> MatrixDecision {
    if input
        .live
        .as_ref()
        .is_some_and(|live| is_current_writer(input, live))
    {
        return decision(RestoreCase::LiveJournal, None);
    }
    match &input.survivor {
        Some(survivor) => match survivor_refusal(input, survivor) {
            None => decision(RestoreCase::StagedHandoff, None),
            Some(reason) => decision(RestoreCase::Incomplete, Some(reason)),
        },
        None => decision(RestoreCase::Incomplete, Some("journal_lineage_lost")),
    }
}

fn is_current_writer(input: &MatrixInput, live: &LiveJournal) -> bool {
    let (meta, record) = (&live.meta, &live.record);
    meta.dataset == input.dataset
        && meta.phase == Phase::Active
        && meta.activation == input.known_activation
        && record.state == State::Active
        && record.dataset == meta.dataset
        && record.generation == meta.generation
        && record.activation == meta.activation
        && record.slot == meta.active_slot
        && record.volume_incarnation == meta.incarnation
}

fn survivor_refusal(input: &MatrixInput, survivor: &Survivor) -> Option<&'static str> {
    let record = &survivor.record;
    if record.dataset != input.dataset || record.activation != input.known_activation {
        // A copy of an older writer: stale, whatever its certificate says.
        Some("survivor_stale")
    } else if !matches!(record.state, State::Eligible | State::Consuming) {
        Some("survivor_not_eligible")
    } else if !survivor.exposure_proven {
        Some("exposure_unproven")
    } else {
        None
    }
}

fn decision(case: RestoreCase, reason: Option<&'static str>) -> MatrixDecision {
    MatrixDecision {
        case,
        epoch_changes: case == RestoreCase::StagedHandoff,
        admission: match case {
            RestoreCase::Incomplete => Admission::Closed,
            RestoreCase::LiveJournal | RestoreCase::StagedHandoff => Admission::AfterSeed,
        },
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::super::allocator::{Meta, Phase};
    use super::super::host_record::{HostRecord, Slot, State};
    use super::{Admission, LiveJournal, MatrixInput, RestoreCase, Survivor, classify};
    use uuid::Uuid;

    fn id(value: u128) -> Uuid {
        Uuid::from_u128(value)
    }

    fn meta() -> Meta {
        Meta {
            dataset: id(1),
            generation: 3,
            activation: id(30),
            phase: Phase::Active,
            active_slot: Slot::A,
            incarnation: id(10),
            designated_target: None,
            target_incarnation: None,
            assignment: None,
            operation: None,
        }
    }

    fn record(slot: Slot, state: State, incarnation: u128) -> HostRecord {
        HostRecord {
            slot,
            dataset: id(1),
            volume_incarnation: id(incarnation),
            state,
            generation: 3,
            activation: id(30),
            child_generation: (state == State::Consuming).then_some(4),
            assignment: Some(id(40)),
            operation: (state == State::Consuming).then_some(id(50)),
            receipt_sha256: "ab".repeat(32),
            registered_lsn: None,
        }
    }

    fn input(live: Option<LiveJournal>, survivor: Option<Survivor>) -> MatrixInput {
        MatrixInput {
            dataset: id(1),
            known_activation: id(30),
            live,
            survivor,
        }
    }

    fn live() -> LiveJournal {
        LiveJournal {
            meta: meta(),
            record: record(Slot::A, State::Active, 10),
        }
    }

    fn survivor(state: State, exposure_proven: bool) -> Survivor {
        Survivor {
            record: record(Slot::B, state, 20),
            exposure_proven,
        }
    }

    #[test]
    fn restore_matrix_three_cases() {
        // 1: live journal, PITR of the CP — the epoch stays.
        let one = classify(&input(Some(live()), Some(survivor(State::Eligible, true))));
        assert_eq!(
            (one.case, one.epoch_changes),
            (RestoreCase::LiveJournal, false)
        );
        assert_eq!(one.admission, Admission::AfterSeed);
        // 2: the writer is gone, a proven eligible survivor takes e+1.
        let two = classify(&input(None, Some(survivor(State::Consuming, true))));
        assert_eq!(
            (two.case, two.epoch_changes),
            (RestoreCase::StagedHandoff, true)
        );
        assert_eq!(two.admission, Admission::AfterSeed);
        // 3: nothing current, or no proof — INCOMPLETE, admission closed.
        let three = classify(&input(None, None));
        assert_eq!(
            (three.case, three.admission, three.reason),
            (
                RestoreCase::Incomplete,
                Admission::Closed,
                Some("journal_lineage_lost")
            )
        );
        let unproven = classify(&input(None, Some(survivor(State::Eligible, false))));
        assert_eq!(unproven.reason, Some("exposure_unproven"));
        assert!(!unproven.epoch_changes);
    }

    #[test]
    fn stale_or_foreign_writers_never_count_as_current() {
        // A live writer of an older activation is a stale copy, not case 1.
        let mut stale = live();
        stale.meta.activation = id(29);
        stale.record.activation = id(29);
        assert_eq!(
            classify(&input(Some(stale), None)).case,
            RestoreCase::Incomplete
        );
        // The record names another volume than the one answering.
        let mut moved = live();
        moved.record.volume_incarnation = id(11);
        assert_eq!(
            classify(&input(Some(moved), None)).case,
            RestoreCase::Incomplete
        );
        // A pending child (reserved, not published) is no live writer.
        let mut pending = live();
        pending.meta.phase = Phase::Pending;
        assert_eq!(
            classify(&input(Some(pending), None)).case,
            RestoreCase::Incomplete
        );
        // A survivor of an older writer, or a retired one.
        let mut old = survivor(State::Eligible, true);
        old.record.activation = id(29);
        assert_eq!(
            classify(&input(None, Some(old))).reason,
            Some("survivor_stale")
        );
        let retired = survivor(State::Retired, true);
        assert_eq!(
            classify(&input(None, Some(retired))).reason,
            Some("survivor_not_eligible")
        );
    }
}

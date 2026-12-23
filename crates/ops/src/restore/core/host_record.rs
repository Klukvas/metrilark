//! Transitions of the slot host record (ADR-0001 §4а):
//! `eligible → consuming(operation, e, e+1) → active(e+1)` on the target
//! volume, `active → retired` on the old writer. Each returns a new record
//! and accepts only the exact retry of itself; anything else is refused.

use std::future::Future;

pub use metrilark_ingestion::journal_init::host_record::{
    HostRecord, MAX_GENERATION, RecordError, RecordLock, RecordStore, Slot, State, parse_lsn,
};
use uuid::Uuid;

use super::allocator::AllocatorError;

/// The host record of one slot under its exclusive lock: a local
/// [`RecordLock`], or the node session that holds that lock on the slot's
/// node while the operator machine runs the operation (4-08 S19d).
pub trait HostRecords: Sync {
    fn read_record(
        &self,
    ) -> impl Future<Output = Result<Option<HostRecord>, AllocatorError>> + Send;
    /// Durable before it returns.
    fn replace_record(
        &self,
        record: &HostRecord,
    ) -> impl Future<Output = Result<(), AllocatorError>> + Send;
}

impl HostRecords for RecordLock {
    async fn read_record(&self) -> Result<Option<HostRecord>, AllocatorError> {
        Ok(self.read()?)
    }
    async fn replace_record(&self, record: &HostRecord) -> Result<(), AllocatorError> {
        Ok(self.replace(record)?)
    }
}

/// Why a transition was refused. Static codes only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The record is in another state than the transition starts from.
    WrongState(&'static str),
    /// Same state, another assignment/operation/identity.
    Conflict,
    /// e+1 is beyond the last generation.
    Exhausted,
}

/// Identity of a registered candidate, readback-proven on the target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Eligibility {
    pub slot: Slot,
    pub dataset: Uuid,
    pub target_incarnation: Uuid,
    pub parent_generation: i32,
    pub parent_activation: Uuid,
    pub assignment: Uuid,
    pub receipt_sha256: String,
    pub registered_lsn: String,
}

/// The first record of a fresh target volume. A volume that already has a
/// record is not fresh: only the exact same eligibility is accepted again.
pub fn eligible(current: Option<&HostRecord>, proof: &Eligibility) -> Result<HostRecord, Refused> {
    let record = HostRecord {
        slot: proof.slot,
        dataset: proof.dataset,
        volume_incarnation: proof.target_incarnation,
        state: State::Eligible,
        generation: proof.parent_generation,
        activation: proof.parent_activation,
        child_generation: None,
        assignment: Some(proof.assignment),
        operation: None,
        receipt_sha256: proof.receipt_sha256.clone(),
        registered_lsn: Some(proof.registered_lsn.clone()),
    };
    match current {
        None => Ok(record),
        Some(existing) if same_registration(existing, &record) => Ok(existing.clone()),
        Some(existing) if existing.state == State::Eligible => Err(Refused::Conflict),
        Some(existing) => Err(Refused::WrongState(state_code(existing.state))),
    }
}

/// `eligible → consuming(operation, e, e+1)`; durable before promote and reserve.
pub fn consume(current: &HostRecord, operation: Uuid) -> Result<HostRecord, Refused> {
    match current.state {
        State::Eligible => {
            let child = current
                .generation
                .checked_add(1)
                .filter(|child| *child <= MAX_GENERATION);
            Ok(HostRecord {
                state: State::Consuming,
                child_generation: Some(child.ok_or(Refused::Exhausted)?),
                operation: Some(operation),
                ..current.clone()
            })
        }
        State::Consuming if current.operation == Some(operation) => Ok(current.clone()),
        State::Consuming => Err(Refused::Conflict),
        state => Err(Refused::WrongState(state_code(state))),
    }
}

/// `consuming → active(e+1, child activation)` after a readback of the published child.
pub fn activate(
    current: &HostRecord,
    operation: Uuid,
    child_activation: Uuid,
) -> Result<HostRecord, Refused> {
    match current.state {
        State::Consuming if current.operation == Some(operation) => Ok(HostRecord {
            state: State::Active,
            generation: current.child_generation.ok_or(Refused::Conflict)?,
            activation: child_activation,
            child_generation: None,
            ..current.clone()
        }),
        State::Active if is_activated(current, operation, child_activation) => Ok(current.clone()),
        State::Consuming | State::Active => Err(Refused::Conflict),
        state => Err(Refused::WrongState(state_code(state))),
    }
}

/// `active → retired` of the old writer, after positive fencing.
pub fn retire(current: &HostRecord) -> Result<HostRecord, Refused> {
    match current.state {
        State::Active => Ok(HostRecord {
            state: State::Retired,
            ..current.clone()
        }),
        State::Retired => Ok(current.clone()),
        state => Err(Refused::WrongState(state_code(state))),
    }
}

pub(crate) fn is_activated(record: &HostRecord, operation: Uuid, child_activation: Uuid) -> bool {
    record.state == State::Active
        && record.operation == Some(operation)
        && record.activation == child_activation
}

fn same_registration(existing: &HostRecord, wanted: &HostRecord) -> bool {
    // The LSN of a retried registration differs; the identity may not.
    existing.state == State::Eligible
        && HostRecord {
            registered_lsn: existing.registered_lsn.clone(),
            ..wanted.clone()
        } == *existing
}

pub(crate) const fn state_code(state: State) -> &'static str {
    match state {
        State::Retired => "host_record_retired",
        State::Eligible => "host_record_eligible",
        State::Consuming => "host_record_consuming",
        State::Active => "host_record_active",
    }
}

#[cfg(test)]
mod tests {
    use super::{Eligibility, Refused, Slot, State, activate, consume, eligible, retire};
    use uuid::Uuid;

    fn id(value: u128) -> Uuid {
        Uuid::from_u128(value)
    }

    pub(crate) fn proof() -> Eligibility {
        Eligibility {
            slot: Slot::B,
            dataset: id(1),
            target_incarnation: id(2),
            parent_generation: 1,
            parent_activation: id(3),
            assignment: id(4),
            receipt_sha256: "cd".repeat(32),
            registered_lsn: "0/3000060".into(),
        }
    }

    #[test]
    fn the_target_walks_eligible_consuming_active_with_exact_retries() {
        let record = eligible(None, &proof()).expect("eligible");
        let retried = Eligibility {
            registered_lsn: "0/4000000".into(),
            ..proof()
        };
        assert_eq!(eligible(Some(&record), &retried), Ok(record.clone()));
        let other = Eligibility {
            assignment: id(9),
            ..proof()
        };
        assert_eq!(eligible(Some(&record), &other), Err(Refused::Conflict));
        let consuming = consume(&record, id(5)).expect("consume");
        assert_eq!(
            (consuming.state, consuming.child_generation),
            (State::Consuming, Some(2))
        );
        assert_eq!(consume(&consuming, id(5)), Ok(consuming.clone()));
        assert_eq!(consume(&consuming, id(6)), Err(Refused::Conflict));
        assert_eq!(
            eligible(Some(&consuming), &proof()),
            Err(Refused::WrongState("host_record_consuming"))
        );
        let active = activate(&consuming, id(5), id(7)).expect("activate");
        assert_eq!(
            (active.state, active.generation, active.activation),
            (State::Active, 2, id(7))
        );
        assert_eq!(activate(&active, id(5), id(7)), Ok(active.clone()));
        assert_eq!(activate(&active, id(5), id(8)), Err(Refused::Conflict));
        assert_eq!(
            consume(&active, id(5)),
            Err(Refused::WrongState("host_record_active"))
        );
        let retired = retire(&active).expect("retire");
        assert_eq!(retire(&retired), Ok(retired.clone()));
        assert_eq!(
            consume(&retired, id(5)),
            Err(Refused::WrongState("host_record_retired"))
        );
    }

    #[test]
    fn the_last_generation_has_no_child() {
        let last = Eligibility {
            parent_generation: super::MAX_GENERATION,
            ..proof()
        };
        let record = eligible(None, &last).expect("eligible");
        assert_eq!(consume(&record, id(5)), Err(Refused::Exhausted));
    }
}

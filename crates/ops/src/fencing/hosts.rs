//! The host side `metrilark failover run` (4-08 S18, its `failover::Hosts`)
//! takes from here once both slices are in main:
//!
//! * `fence(operation)` → [`super::provider::fence_writer`] over the real
//!   [`super::provider::ProviderFence`] adapter (none yet: O-1/O-9), with
//!   the old writer's host record, the candidate's slot as `keep`,
//!   `fenced_by: None` and [`super::Deadlines::PRODUCTION`];
//! * `promote(operation, fence)` → [`promote_behind_fence`] with
//!   [`super::node::NodeWriters`] over [`super::node::SshNodes`] and the
//!   local promote actor;
//! * `close`, `open_ingest`, `start_salt_rotator`, `open_api` →
//!   [`super::node::NodeChannel::run`] with the matching
//!   [`super::node::NodeStep`] on the candidate's node.
//!
//! `failure` (external heartbeat, provider status) is not a node step and
//! stays with S18.

use uuid::Uuid;

use super::{Deadlines, Stopped, drain};
use crate::restore::core::allocator::{self, JournalPrimary};
use crate::restore::core::host_record::{HostRecords, RecordLock};
use crate::restore::core::promote_actor::{
    FenceReceipt, FrozenCandidate, LocalActor, Preconditions, PromotionReceipt, promote,
};

/// One promotion behind a proven fence.
#[derive(Debug)]
pub struct Behind<'a, R = RecordLock> {
    pub operation: Uuid,
    /// The candidate's host record, locked for the whole run.
    pub record: &'a R,
    pub fence: &'a FenceReceipt,
    pub frozen: &'a FrozenCandidate,
    pub deadlines: Deadlines,
}

// By hand: a derive would ask `R: Copy` of the record behind the reference.
impl<R> Clone for Behind<'_, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<R> Copy for Behind<'_, R> {}

/// ADR-0001 §4 step 4: durable `consuming`, the drain of every writer,
/// then the one local promotion; resumes from the actor's receipt.
pub async fn promote_behind_fence(
    journal: &mut impl JournalPrimary,
    writers: &mut impl drain::Writers,
    actor: &mut impl LocalActor,
    plan: &Behind<'_, impl HostRecords>,
) -> Result<PromotionReceipt, Stopped> {
    let consuming = allocator::consume(journal, plan.record, plan.operation).await?;
    let drained = drain::drain(writers, plan.operation, &plan.deadlines).await?;
    Ok(promote(
        actor,
        Preconditions {
            record: &consuming,
            operation: plan.operation,
            fence: Some(plan.fence),
            drain: Some(&drained),
            frozen: plan.frozen,
        },
    )
    .await?)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::super::fake::{
        Actor, DEADLINES, Journal, Log, OPERATION, Operator, SYSTEM_IDENTIFIER, Scratch, candidate,
        id, meta,
    };
    use super::{Behind, promote_behind_fence};
    use crate::restore::core::host_record::{Slot, State};
    use crate::restore::core::promote_actor::{FenceReceipt, FrozenCandidate};

    /// S18's `promote` step: consume, drain, one promotion; a retry
    /// resumes from the receipt and does not promote again.
    #[tokio::test]
    async fn the_promotion_behind_a_fence_consumes_drains_and_promotes_once() {
        let log = Log::default();
        let scratch = Scratch::new("hosts-promote");
        let record = scratch.store("slot_b").lock().expect("lock");
        record.replace(&candidate()).expect("eligible candidate");
        let mut journal = Journal {
            log: log.clone(),
            meta: Arc::new(Mutex::new(meta())),
            sampler: Arc::new(Mutex::new(false)),
            reserve_refusal: None,
        };
        let mut writers = Operator::new(log.clone());
        let mut actor = Actor {
            log: log.clone(),
            promoted: false,
            receipt: None,
        };
        let fence = FenceReceipt {
            operation: id(OPERATION),
            fenced_slot: Slot::A,
            fenced_activation: id(30),
        };
        let frozen = FrozenCandidate {
            system_identifier: SYSTEM_IDENTIFIER,
            parent_timeline: 1,
        };
        let plan = Behind {
            operation: id(OPERATION),
            record: &record,
            fence: &fence,
            frozen: &frozen,
            deadlines: DEADLINES,
        };
        let first = promote_behind_fence(&mut journal, &mut writers, &mut actor, &plan).await;
        let receipt = first.expect("promoted");
        assert_eq!(receipt.operation, id(OPERATION));
        assert_eq!(
            log.calls(),
            [
                "stop_applications",
                "close_pools",
                "writer_sessions",
                "promote"
            ]
        );
        let again = promote_behind_fence(&mut journal, &mut writers, &mut actor, &plan).await;
        assert_eq!(again, Ok(receipt));
        assert_eq!(
            log.calls()
                .iter()
                .filter(|call| **call == "promote")
                .count(),
            1
        );
        let state = record.read().expect("read").expect("record").state;
        assert_eq!(state, State::Consuming);
    }
}

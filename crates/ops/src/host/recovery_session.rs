//! Exactly one bounded step-9 exchange using the operator's pinned node
//! channel. No database URL, filesystem path or account is accepted here.
use super::{
    Closed, Node, RecoveryHold, Registration, Slot, storage,
    wire::{self, Job, ResultPin, Step},
};
use crate::fencing::{node::SshNodes, node_step::NodeStep};
use crate::restore::core::host_record::{HostRecord, State};
use metrilark_ingestion::budget_sampler::seed::Operation;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    time::timeout,
};
use uuid::Uuid;
#[path = "recovery_audit.rs"]
mod audit;
#[cfg(feature = "test-hooks")]
pub(crate) use audit::RemoteAudit;

/// How long the node waits for the operator's one request frame. The
/// node's budget for the whole step covers it and the actor's limit.
pub(in crate::host) const REQUEST_LIMIT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug)]
pub enum Endpoint<'a> {
    Local(Slot),
    /// Test installations only, until the two-node drill is complete.
    Remote(&'a SshNodes, Slot),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    version: u8,
    nonce: Uuid,
    environment: String,
    slot: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    volume: Option<Uuid>,
    op: Operation,
    step: Step,
}

impl Call {
    fn challenge(&self) -> Result<[u8; 32], Closed> {
        let mut hash = Sha256::new().chain_update(b"metrilark-recovery-session-v1\0");
        serde_json::to_writer(&mut hash, self).map_err(|_| Closed::Envelope)?;
        Ok(hash.finalize().into())
    }

    fn validate(&self, slot: Slot, operation: Uuid, environment: &str) -> Result<(), Closed> {
        if self.version != 1
            || self.nonce.is_nil()
            || self.environment != "test"
            || environment != self.environment
            || self.slot != slot.as_str()
            || self.op.operation_id != operation
        {
            return Err(Closed::Session);
        }
        check_volume(slot, &self.op, self.volume)
    }

    fn job(self, sampler_uid: u32) -> Job {
        Job {
            slot: self.slot,
            op: self.op,
            step: self.step,
            sampler_uid,
        }
    }
}

fn check_volume(slot: Slot, op: &Operation, volume: Option<Uuid>) -> Result<(), Closed> {
    if op.unchanged_journal()? != volume.is_some()
        || volume.is_some_and(|id| id.is_nil() || slot != Slot::A)
    {
        return Err(Closed::Provenance);
    }
    Ok(())
}

pub(in crate::host) fn bootstrap_record(record: &HostRecord, volume: Uuid) -> bool {
    record.slot == Slot::A
        && record.state == State::Active
        && record.generation == 1
        && !volume.is_nil()
        && record.volume_incarnation == volume
        && record.operation.is_none()
        && record.assignment.is_none()
        && record.child_generation.is_none()
        && record.registered_lsn.is_none()
}

pub(super) fn active(
    record: &HostRecord,
    slot: Slot,
    op: &Operation,
    volume: Option<Uuid>,
) -> Result<(), Closed> {
    check_volume(slot, op, volume)?;
    if record.slot != slot
        || record.state != State::Active
        || if let Some(volume) = volume {
            !bootstrap_record(record, volume)
        } else {
            record.operation != Some(op.operation_id)
        }
        || record.dataset != op.target.dataset_id
        || record.generation != op.target.epoch
        || record.activation != op.target.activation_id
        || record.child_generation.is_some()
    {
        return Err(Closed::Provenance);
    }
    Ok(())
}

pub(in crate::host) async fn serve(
    node: &Node,
    hold: &RecoveryHold,
    operation: Uuid,
) -> Result<(), Closed> {
    let (config, actor_uid) = Registration::load(node.slot)?;
    if config.environment != "test" {
        return Err(Closed::Session);
    }
    let mut input = tokio::io::stdin();
    let call: Call = timeout(REQUEST_LIMIT, async {
        let request: Call = wire::read(&mut input).await?;
        if !matches!(request.step, Step::RetainedAudit { .. }) {
            wire::end(&mut input).await?;
        }
        Ok::<Call, Closed>(request)
    })
    .await
    .map_err(|_| Closed::Session)??;
    call.validate(node.slot, operation, &config.environment)?;
    if matches!(call.step, Step::RetainedAudit { .. }) {
        return Box::pin(audit::serve(call, input, hold)).await;
    }
    let challenge = call.challenge()?;
    let volume = call.volume;
    let job = call.job(config.sampler_uid);
    let reply = run_local(node, hold, &config, actor_uid, &job, volume).await?;
    let mut output = tokio::io::stdout();
    wire::write(&mut output, &challenge).await?;
    job.send_result(&mut output, &reply).await?;
    output.flush().await.map_err(|_| Closed::Session)
}

/// The record checked and the actor run under `hold`, which keeps every
/// opening step and wipe of this slot off for the whole run (item 1).
pub(super) async fn run_local(
    node: &Node,
    hold: &RecoveryHold,
    config: &Registration,
    actor_uid: u32,
    job: &Job,
    volume: Option<Uuid>,
) -> Result<ResultPin, Closed> {
    if config.environment != "test" {
        return Err(Closed::Session);
    }
    job.binding()?;
    let lock = hold.record();
    let current = lock
        .read()
        .map_err(|_| Closed::Session)?
        .ok_or(Closed::Provenance)?;
    active(&current, node.slot, &job.op, volume)?;
    let reply = storage::run(config, actor_uid, &job.op, job.step.clone()).await?;
    if lock.read().map_err(|_| Closed::Session)?.as_ref() != Some(&current)
        || (matches!(job.step, Step::Retained { .. })
            && &Registration::load(node.slot)?.0 != config)
    {
        return Err(Closed::Conflict);
    }
    Ok(reply)
}

fn trailer(slot: Slot, step: NodeStep, operation: Uuid) -> String {
    let line = crate::host::steps::completion(slot, step, operation);
    format!("{line}\n")
}

async fn answer(
    reader: &mut (impl AsyncRead + Unpin),
    slot: Slot,
    call: Call,
) -> Result<ResultPin, Closed> {
    let echo: [u8; 32] = wire::read(reader).await?;
    if echo != call.challenge()? {
        return Err(Closed::Conflict);
    }
    let id = call.op.operation_id;
    // This local verifier never selects or launches a service identity.
    let reply = call.job(0).receive_body(reader).await?;
    finish(reader, slot, NodeStep::RecoverySession(slot), id).await?;
    Ok(reply)
}

pub(super) async fn finish(
    reader: &mut (impl AsyncRead + Unpin),
    slot: Slot,
    step: NodeStep,
    id: Uuid,
) -> Result<(), Closed> {
    let expected = trailer(slot, step, id);
    let mut line = vec![0; expected.len()];
    reader
        .read_exact(&mut line)
        .await
        .map_err(|_| Closed::Session)?;
    if line != expected.as_bytes() {
        return Err(Closed::Session);
    }
    wire::end(reader).await?;
    Ok(())
}

pub(super) async fn request(
    nodes: &SshNodes,
    slot: Slot,
    op: &Operation,
    step: Step,
    volume: Option<Uuid>,
) -> Result<ResultPin, Closed> {
    let command = NodeStep::RecoverySession(slot);
    let call = Call {
        version: 1,
        nonce: Uuid::new_v4(),
        environment: nodes.environment().into(),
        slot: slot.as_str().into(),
        volume,
        op: op.clone(),
        step,
    };
    call.validate(slot, op.operation_id, nodes.environment())?;
    exchange(
        nodes,
        slot,
        command,
        op.operation_id,
        call,
        async |reader, call| answer(reader, slot, call).await,
    )
    .await
}

pub(super) async fn exchange<C: Serialize, T>(
    nodes: &SshNodes,
    slot: Slot,
    command: NodeStep,
    id: Uuid,
    call: C,
    read: impl AsyncFnOnce(&mut tokio::process::ChildStdout, C) -> Result<T, Closed>,
) -> Result<T, Closed> {
    timeout(command.deadline(), async {
        let mut child = nodes
            .session(slot, command, id)
            .map_err(|_| Closed::Session)?;
        let mut input = child.stdin.take().ok_or(Closed::Session)?;
        let mut output = child.stdout.take().ok_or(Closed::Session)?;
        wire::write(&mut input, &call).await?;
        input.shutdown().await.map_err(|_| Closed::Session)?;
        drop(input);
        let reply = read(&mut output, call).await?;
        if !child.wait().await.map_err(|_| Closed::Session)?.success() {
            return Err(Closed::Session);
        }
        Ok(reply)
    })
    .await
    .map_err(|_| Closed::Session)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_ingestion::budget_sampler::seed::sink_actor::gap::ReceiptRef;

    fn call() -> Call {
        let job = super::super::tests::job();
        Call {
            version: 1,
            nonce: Uuid::new_v4(),
            environment: "test".into(),
            slot: job.slot,
            volume: None,
            op: job.op,
            step: job.step,
        }
    }

    #[test]
    fn only_a_matching_test_slot_with_published_child_can_answer() {
        let mut c = call();
        let id = c.op.operation_id;
        assert!(c.validate(Slot::A, id, "test").is_ok());
        assert!(c.validate(Slot::B, id, "test").is_err());
        assert!(c.validate(Slot::A, Uuid::new_v4(), "test").is_err());
        assert!(c.validate(Slot::A, id, "staging").is_err());
        c.environment = "production".into();
        assert!(c.validate(Slot::A, id, "production").is_err());
        c.environment = "test".into();
        c.nonce = Uuid::nil();
        assert!(c.validate(Slot::A, id, "test").is_err());
        let target = &c.op.target;
        let mut record = HostRecord::bootstrap(
            target.dataset_id,
            Uuid::new_v4(),
            target.activation_id,
            &"1".repeat(64),
        );
        record.generation = target.epoch;
        record.operation = Some(id);
        assert!(active(&record, Slot::A, &c.op, None).is_ok());
        assert!(active(&record, Slot::A, &c.op, Some(Uuid::new_v4())).is_err());
        for case in 0..7 {
            let mut r = record.clone();
            match case {
                0 => r.operation = None,
                1 => r.state = State::Retired,
                2 => r.child_generation = Some(3),
                3 => r.dataset = Uuid::new_v4(),
                4 => r.activation = Uuid::new_v4(),
                5 => r.generation -= 1,
                _ => r.slot = Slot::B,
            }
            assert!(active(&r, Slot::A, &c.op, None).is_err());
        }
    }

    #[test]
    fn unchanged_journal_requires_the_original_active_record_and_full_scope() {
        use metrilark_ingestion::budget_sampler::seed::OrganizationScope;
        let mut job = super::super::tests::job();
        let origin = job.op.source.cp_cursor.origin;
        job.op.target = origin;
        job.op.scope.organization = OrganizationScope::All;
        let mut record = HostRecord::bootstrap(
            origin.dataset_id,
            Uuid::new_v4(),
            origin.activation_id,
            &"1".repeat(64),
        );
        assert!(job.binding().is_ok());
        let volume = Some(record.volume_incarnation);
        assert!(active(&record, Slot::A, &job.op, volume).is_ok());
        assert!(active(&record, Slot::A, &job.op, None).is_err());
        assert!(active(&record, Slot::A, &job.op, Some(Uuid::new_v4())).is_err());
        record.registered_lsn = Some("0/1".into());
        assert!(active(&record, Slot::A, &job.op, volume).is_err());
        record.registered_lsn = None;
        record.operation = Some(job.op.operation_id);
        assert!(active(&record, Slot::A, &job.op, volume).is_err());
        record.operation = None;
        record.child_generation = Some(2);
        assert!(active(&record, Slot::A, &job.op, volume).is_err());
        job.op.scope.organization = OrganizationScope::One(Uuid::new_v4());
        assert!(job.binding().is_err());
        job.op.scope.organization = OrganizationScope::All;
        job.op.target.activation_id = Uuid::new_v4();
        assert!(job.binding().is_err());
    }

    #[tokio::test]
    async fn retained_session_binds_the_original_volume_pause_and_audit_pin() -> Result<(), Closed>
    {
        for case in 0..6 {
            let mut request = call();
            request.op.target = request.op.source.frozen_cut.origin;
            request.volume = Some(Uuid::new_v4());
            let operation = request.op.operation_id;
            let Step::Before {
                exposure_id: pause,
                mut journal,
            } = request.step
            else {
                unreachable!()
            };
            journal.oldest = request.op.source.cp_cursor.position;
            request.step = Step::Retained {
                pause,
                journal,
                expected: Some([7; 32]),
            };
            let mut bytes = Vec::new();
            wire::write(&mut bytes, &request).await?;
            let received: Call = wire::read(&mut bytes.as_slice()).await?;
            received.validate(Slot::A, operation, "test")?;
            let mut reply = Vec::new();
            wire::write(&mut reply, &received.challenge()?).await?;
            let result = ResultPin::Retained {
                operation,
                pause,
                digest: Some([9; 32]),
            };
            received.job(22002).send_result(&mut reply, &result).await?;
            reply.extend_from_slice(
                trailer(Slot::A, NodeStep::RecoverySession(Slot::A), operation).as_bytes(),
            );
            let Step::Retained {
                pause,
                expected,
                journal,
            } = &mut request.step
            else {
                unreachable!()
            };
            match case {
                0 => (),
                1 => request.volume = Some(Uuid::new_v4()),
                2 => *pause = Uuid::new_v4(),
                3 => *expected = Some([8; 32]),
                4 => *expected = None,
                _ => journal.highwater.continuity_id = Some(Uuid::new_v4()),
            }
            assert_eq!(
                answer(&mut reply.as_slice(), Slot::A, request)
                    .await
                    .is_ok(),
                case == 0
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn stale_or_incomplete_node_replies_never_release_a_pin() -> Result<(), Closed> {
        for case in 0..7 {
            let request = call();
            let operation = request.op.operation_id;
            let mut bytes = Vec::new();
            wire::write(&mut bytes, &request).await?;
            let mut received: Call = wire::read(&mut bytes.as_slice()).await?;
            received.validate(Slot::A, operation, "test")?;
            if case == 1 {
                received.nonce = Uuid::new_v4();
            }
            if case == 2 {
                received.op.operation_id = Uuid::new_v4();
            }
            let mut reply = Vec::new();
            wire::write(&mut reply, &received.challenge()?).await?;
            let job = received.job(22002);
            let pin = ResultPin::Before {
                window: None,
                source: ReceiptRef {
                    id: Uuid::from_u128(7),
                    sha256: [5; 32],
                },
                sealed_until: job.op.scope.from_hour,
            };
            job.send_result(&mut reply, &pin).await?;
            let slot = if case == 3 { Slot::B } else { Slot::A };
            if case != 4 {
                reply.extend_from_slice(
                    trailer(slot, NodeStep::RecoverySession(slot), operation).as_bytes(),
                );
            }
            if case == 5 {
                reply.push(0);
            }
            if case == 6 {
                reply.truncate(18);
            }
            assert_eq!(
                answer(&mut reply.as_slice(), Slot::A, request)
                    .await
                    .is_ok(),
                case == 0
            );
        }
        Ok(())
    }
}

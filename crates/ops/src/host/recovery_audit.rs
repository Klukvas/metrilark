//! A single SSH child and a single registered owner for both reads.
//! The operator requests the second read only after staging the audit row.
use super::super::RegisteredRetained;
use super::{Call, Closed, RecoveryHold, Step, wire};
use metrilark_metering::restore_capture::RecoverySeal;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::{io::AsyncWriteExt, time::timeout};
use uuid::Uuid;
#[cfg(feature = "test-hooks")]
use {
    super::{Slot, finish},
    crate::fencing::{node::SshNodes, node_step::NodeStep},
    crate::restore::journal::exposure::ExposureSnapshot,
    metrilark_ingestion::budget_sampler::seed::Operation,
    tokio::process::Child,
};

const LIMIT: Duration = Duration::from_secs(30);
#[cfg(feature = "test-hooks")]
const STEP: NodeStep = NodeStep::RecoverySession(Slot::A);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    challenge: [u8; 32],
    nonce: Uuid,
    pin: [u8; 32],
    seal: RecoverySeal,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirm {
    challenge: [u8; 32],
    nonce: Uuid,
}

#[cfg(feature = "test-hooks")]
impl Reply {
    fn check(&self, challenge: [u8; 32], nonce: Uuid) -> Result<(), Closed> {
        if self.challenge != challenge || self.nonce != nonce || self.pin == [0; 32] {
            return Err(Closed::Conflict);
        }
        Ok(())
    }
}

pub(super) async fn serve(
    call: Call,
    mut input: tokio::io::Stdin,
    hold: &RecoveryHold,
) -> Result<(), Closed> {
    let challenge = call.challenge()?;
    let Step::RetainedAudit { journal, pause } = call.step else {
        return Err(Closed::Session);
    };
    if pause.is_nil() {
        return Err(Closed::Provenance);
    }
    crate::restore::services::retained::status_pin(&call.op, &journal)?;
    let volume = call.volume.ok_or(Closed::Provenance)?;
    let mut host = RegisteredRetained::start_held(&call.op, volume, hold).await?;
    let mut output = tokio::io::stdout();
    let result = timeout(LIMIT, async {
        let mut nonce = call.nonce;
        for last in [false, true] {
            if last {
                let next: Confirm = wire::read(&mut input).await?;
                if next.challenge != challenge || next.nonce.is_nil() || next.nonce == nonce {
                    return Err(Closed::Conflict);
                }
                wire::end(&mut input).await?;
                nonce = next.nonce;
            }
            host.check()?;
            let (pin, seal) = Box::pin(host.actor.read(&call.op, &journal, pause, last)).await?;
            host.check()?;
            wire::write(
                &mut output,
                &Reply {
                    challenge,
                    nonce,
                    pin,
                    seal,
                },
            )
            .await?;
            output.flush().await.map_err(|_| Closed::Session)?;
        }
        host.check()
    })
    .await;
    host.actor.close().await;
    result.map_err(|_| Closed::Session)?
}

/// The operator's end of the node read; only the live drills drive it.
#[cfg(feature = "test-hooks")]
pub(crate) struct RemoteAudit {
    child: Child,
    challenge: [u8; 32],
    first: Uuid,
    operation: Uuid,
}

#[cfg(feature = "test-hooks")]
impl RemoteAudit {
    pub(crate) async fn begin(
        nodes: &SshNodes,
        op: &Operation,
        volume: Uuid,
        journal: &ExposureSnapshot,
        pause: Uuid,
    ) -> Result<Self, Closed> {
        let call = Call {
            version: 1,
            nonce: Uuid::new_v4(),
            environment: nodes.environment().into(),
            slot: Slot::A.as_str().into(),
            volume: Some(volume),
            op: op.clone(),
            step: Step::RetainedAudit {
                journal: Box::new(journal.clone()),
                pause,
            },
        };
        call.validate(Slot::A, op.operation_id, "test")?;
        let challenge = call.challenge()?;
        let mut child = nodes
            .session(Slot::A, STEP, op.operation_id)
            .map_err(|_| Closed::Session)?;
        let input = child.stdin.as_mut().ok_or(Closed::Session)?;
        timeout(LIMIT, wire::write(input, &call))
            .await
            .map_err(|_| Closed::Session)??;
        Ok(Self {
            child,
            challenge,
            first: call.nonce,
            operation: op.operation_id,
        })
    }

    pub(crate) async fn read(&mut self, last: bool) -> Result<([u8; 32], RecoverySeal), Closed> {
        timeout(LIMIT, async {
            let nonce = if last {
                let nonce = Uuid::new_v4();
                let mut input = self.child.stdin.take().ok_or(Closed::Session)?;
                wire::write(
                    &mut input,
                    &Confirm {
                        challenge: self.challenge,
                        nonce,
                    },
                )
                .await?;
                input.shutdown().await.map_err(|_| Closed::Session)?;
                nonce
            } else {
                self.first
            };
            let output = self.child.stdout.as_mut().ok_or(Closed::Session)?;
            let reply: Reply = wire::read(output).await?;
            reply.check(self.challenge, nonce)?;
            if last {
                finish(output, Slot::A, STEP, self.operation).await?;
                if !self
                    .child
                    .wait()
                    .await
                    .map_err(|_| Closed::Session)?
                    .success()
                {
                    return Err(Closed::Session);
                }
            }
            Ok((reply.pin, reply.seal))
        })
        .await
        .map_err(|_| Closed::Session)?
    }
}

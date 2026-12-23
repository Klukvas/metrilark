//! One cold comparison. The actor transfers the original two streams to
//! a separate verifier over an inherited socket. Only the aggregate reply
//! crosses the supervisor channel.
use super::{HoursJob, Manifest, Proof};
use crate::{
    backup::{
        ledger::{LedgerCopy, LedgerPin},
        plan::Plan,
    },
    host::recovery::{
        Closed, Endpoint, storage,
        wire::{self, ResultPin, Step},
    },
    restore::{
        cp_failover::ledger_gap::HoursSource,
        verify::{
            Outcome,
            ledger::{LedgerSnapshot, LiveObservation, transport::LiveCheckpoint},
        },
    },
};
use chrono::Utc;
use metrilark_ingestion::budget_sampler::seed::{Operation, sink_actor::SeedStore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::{io::AsyncWriteExt, net::UnixStream, time::timeout};
use uuid::Uuid;

#[path = "recovery_compare_launch.rs"]
pub(in crate::host::recovery) mod launch;

#[cfg(test)]
#[path = "recovery_compare_tests.rs"]
mod tests;

const LIMIT: Duration = Duration::from_secs(90);

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Check {
    nonce: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verification: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    close_of: Option<[u8; 32]>,
    copy: LedgerPin,
}

impl Check {
    pub(super) fn validate(&self) -> Result<(), Closed> {
        if self.nonce.is_nil()
            || self.verification.is_some_and(|id| id.is_nil())
            || self
                .close_of
                .is_some_and(|pin| pin == [0; 32] || self.verification.is_none())
            || self.copy.manifest_sha256 == [0; 32]
            || self.copy.through < self.copy.from
            || self.copy.through >= self.copy.point.finished_at.date_naive()
            || self.copy.point.started_at > self.copy.point.finished_at
            || self.copy.point.expires_at <= self.copy.point.finished_at
            || self.copy.point.store != crate::backup::manifest::Store::Ledger
            || !crate::backup::manifest::valid_backup_id(&self.copy.point.backup_id)
            || self.copy.point.finished_at > self.copy.at
        {
            return Err(Closed::Provenance);
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Summary {
    Passed {
        archive_days: u64,
        sealed_rows: u64,
        analytics_checked: u64,
    },
    AnalyticsMismatch,
    AnalyticsUnavailable,
    ArchiveUnavailable,
    Rejected,
    NoComparableHours,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::host::recovery) struct Reply {
    challenge: [u8; 32],
    summary: Summary,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    operation: Operation,
    job: HoursJob,
}

impl HoursJob {
    pub(super) fn recheck_nonce(&self) -> Option<Uuid> {
        let check = self.comparison.as_ref()?;
        check.verification.map(|_| check.nonce)
    }

    pub(in crate::host::recovery) fn closing(&self) -> bool {
        self.comparison
            .as_ref()
            .is_some_and(|check| check.close_of.is_some())
    }

    pub(in crate::host::recovery) fn challenge(&self, op: &Operation) -> Result<[u8; 32], Closed> {
        self.comparison
            .as_ref()
            .ok_or(Closed::Provenance)?
            .validate()?;
        let mut hash = Sha256::new().chain_update(b"metrilark-recovery-compare-v1\0");
        serde_json::to_writer(&mut hash, &(op, self)).map_err(|_| Closed::Envelope)?;
        Ok(hash.finalize().into())
    }

    pub(in crate::host::recovery) fn validate_reply(
        &self,
        op: &Operation,
        reply: &Reply,
    ) -> Result<(), Closed> {
        let check = self.comparison.as_ref().ok_or(Closed::Provenance)?;
        if self.closing() || reply.challenge != self.challenge(op)? {
            return Err(Closed::Conflict);
        }
        if let Summary::Passed {
            archive_days,
            analytics_checked,
            ..
        } = reply.summary
            && (analytics_checked == 0
                || i64::try_from(archive_days)
                    != Ok((check.copy.through - check.copy.from).num_days() + 1))
        {
            return Err(Closed::Conflict);
        }
        Ok(())
    }

    pub(super) async fn exchange(
        &self,
        op: &Operation,
        manifest: &Manifest,
        saved: &LiveCheckpoint,
        store: &SeedStore,
    ) -> Result<Reply, Closed> {
        let mut socket = launch::actor_socket()?;
        timeout(LIMIT, async {
            let request = Request {
                operation: op.clone(),
                job: self.clone(),
            };
            wire::write(&mut socket, &request).await?;
            wire::write(&mut socket, manifest).await?;
            saved.relay(store, &mut socket).await?;
            let reply: Reply = wire::read(&mut socket).await?;
            wire::end(&mut socket).await?;
            self.validate_reply(op, &reply)?;
            Ok(reply)
        })
        .await
        .map_err(|_| Closed::Session)?
    }

    pub(crate) async fn compare(
        mut self,
        endpoint: Endpoint<'_>,
        source: &HoursSource,
        copy: LedgerPin,
        verification: Option<Uuid>,
    ) -> Result<Summary, Closed> {
        self.comparison = Some(Box::new(Check {
            nonce: Uuid::new_v4(),
            verification,
            close_of: None,
            copy,
        }));
        self.kind(&source.operation)?;
        let step = Step::Hours {
            job: Box::new(self.clone()),
        };
        let ResultPin::Compared { proof, reply } = Box::pin(storage::invoke(
            endpoint,
            &source.operation,
            step,
            Some(source.volume),
        ))
        .await?
        else {
            return Err(Closed::Conflict);
        };
        self.validate(&source.operation, &proof)?;
        self.validate_reply(&source.operation, &reply)?;
        if verification.is_some() {
            Box::pin(self.finish_comparison(endpoint, source, reply.challenge)).await?;
        }
        Ok(reply.summary)
    }

    // After object and analytics I/O, launch both producers in a new
    // session. The first reply can never acknowledge this second read.
    async fn finish_comparison(
        mut self,
        endpoint: Endpoint<'_>,
        source: &HoursSource,
        original: [u8; 32],
    ) -> Result<(), Closed> {
        let check = self.comparison.as_mut().ok_or(Closed::Provenance)?;
        check.close_of = Some(original);
        check.nonce = Uuid::new_v4();
        let op = &source.operation;
        self.kind(op)?;
        let step = Step::Hours {
            job: Box::new(self.clone()),
        };
        let ResultPin::Rechecked { proof, challenge } =
            Box::pin(storage::invoke(endpoint, op, step, Some(source.volume))).await?
        else {
            return Err(Closed::Conflict);
        };
        self.validate(op, &proof)?;
        if challenge != self.challenge(op)? {
            return Err(Closed::Conflict);
        }
        Ok(())
    }
}

async fn read_snapshot(
    socket: &mut UnixStream,
    op: &Operation,
    job: &HoursJob,
    proof: &Proof,
) -> Result<LedgerSnapshot, Closed> {
    let saved = job.validate(op, proof)?;
    let manifest: Manifest = wire::read(socket).await?;
    if manifest.scope != job.scope() || manifest.pin()? != job.manifest_pin()? {
        return Err(Closed::Conflict);
    }
    let inventory = manifest.inventory(op, job.status)?;
    saved.receive(inventory, socket).await
}

async fn evaluate(
    check: &Check,
    snapshot: &LedgerSnapshot,
    stores: launch::Readers,
) -> Result<Summary, Closed> {
    let pin = &check.copy;
    let plan = Plan {
        at: pin.at,
        pg: None,
        ch: None,
        ledger: Some(pin.point.clone()),
    };
    let read = async || LedgerCopy::read(&stores.evidence, &plan, Utc::now()).await;
    let Ok(copy) = read().await else {
        return Ok(Summary::ArchiveUnavailable);
    };
    if copy.pin() != pin {
        return Err(Closed::Conflict);
    }
    if copy.verify_versions(&stores.versions).await.is_err() {
        return Ok(Summary::ArchiveUnavailable);
    }
    let result = Box::pin(LiveObservation::replay(
        snapshot,
        &copy,
        &stores.archive,
        &stores.analytics,
    ))
    .await;
    let Ok(again) = read().await else {
        return Ok(Summary::ArchiveUnavailable);
    };
    if again.pin() != pin {
        return Err(Closed::Conflict);
    }
    summarize(result)
}

fn summarize(result: Outcome) -> Result<Summary, Closed> {
    Ok(match result {
        Outcome::Passed(details) if details["analytics_mismatches"] == 0 => {
            // Diagnostics may legitimately exclude every project-hour. Such a
            // result cannot attest that live analytics matched the ledger.
            if details["analytics_checked"] == 0 {
                return Ok(Summary::NoComparableHours);
            }
            let count = |key: &str| details[key].as_u64().ok_or(Closed::Envelope);
            Summary::Passed {
                archive_days: count("archive_days")?,
                sealed_rows: count("sealed_rows")?,
                analytics_checked: count("analytics_checked")?,
            }
        }
        Outcome::Failed {
            code: "ledger_clickhouse_mismatch",
            ..
        } => Summary::AnalyticsMismatch,
        Outcome::Unavailable {
            code: "ledger_clickhouse_read",
        } => Summary::AnalyticsUnavailable,
        Outcome::Unavailable { code }
            if code.starts_with("ledger_archive") || code.starts_with("archive_") =>
        {
            Summary::ArchiveUnavailable
        }
        _ => Summary::Rejected,
    })
}

pub async fn worker() -> Result<(), Closed> {
    let mut socket = launch::worker_socket()?;
    timeout(LIMIT, async {
        let ticket: launch::Ticket = wire::read(&mut socket).await?;
        let Request { operation, job } = wire::read(&mut socket).await?;
        job.kind(&operation)?;
        let challenge = job.challenge(&operation)?;
        ticket.check(challenge)?;
        let check = job.comparison.as_ref().ok_or(Closed::Provenance)?;
        let prior = job.prior.as_ref().ok_or(Closed::Provenance)?;
        let snapshot = Box::pin(read_snapshot(&mut socket, &operation, &job, prior)).await?;
        ticket.check(challenge)?;
        let summary = Box::pin(evaluate(check, &snapshot, launch::readers(&ticket)?)).await?;
        ticket.check(challenge)?;
        let reply = Reply { challenge, summary };
        job.validate_reply(&operation, &reply)?;
        wire::write(&mut socket, &reply).await?;
        socket.shutdown().await.map_err(|_| Closed::Session)
    })
    .await
    .map_err(|_| Closed::Session)?
}

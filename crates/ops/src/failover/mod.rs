//! `metrilark failover` (4-08 S18): steps 3–6 of ADR-0001 §4 with their
//! preconditions and fencing, and steps 1–11a of ADR-0008 п. 14 in the order
//! ADR-0001 §4 gives them. No SQL here: the control-plane steps are the
//! `cp_failover` steps of 4-07 ([`ControlPlane`] over
//! [`crate::restore::cp_failover::Failover`]), the hosts and the journal are
//! ports their adapters implement (provider fencing, the local actor and the
//! journal hand-off: 4-08 S19, 4-07 S23).
//!
//! | ADR-0008 | what                                                          |
//! |----------|---------------------------------------------------------------|
//! | —        | ADR-0001 §4 steps 1–2: failure confirmed from outside; an open |
//! |          | degradation window needs the operator's acceptance of its loss|
//! | 1        | API and ingestion 503, jobs and the salt rotator stopped      |
//! | 3        | fencing of the old primary, then the local promotion of the   |
//! |          | journal and the control plane: never without a fence receipt  |
//! | 3a       | `salt_restore_check()`, the first write after promotion       |
//! | 1        | `maintenance_pause` rows and `journal_meta.maint_paused_at`   |
//! | 4        | `registry reconcile`; an unreachable copy defers it: the      |
//! |          | deletion runner stays paused, scheduled purges move to +72 h, |
//! |          | a WARN for the operator (ADR-0007 п. 11)                      |
//! | 5, 5a    | auth and account deletions, then `export_keys_shred()`        |
//! | 6        | old letters cancelled, provider calls held                    |
//! | 7–9      | journal hand-off up to the final seed: decides admission      |
//! | 10       | `api billing-reconcile`; a provider down keeps billing closed |
//! | 11       | ingestion on the local primary, then the salt rotator         |
//! | 11a      | the cabinet API without reports and exports, cache reset      |
//!
//! Before the first host or control-plane call every adapter the run needs
//! must be wired ([`Hosts::ready`], [`Journal::ready`]): a run that would
//! stop at step 8 after fencing, promoting and logging everyone out never
//! starts. A refusal stops the run where it is and opens nothing. A confirmed
//! deletion of the last owner leaves a durable assignment alert at step 5.
//!
//! Every step from 3a on leaves an `operator_event` `failover.run` row with
//! `details.step`; the steps before 3a are recorded right after it, because
//! the control plane is a read-only replica until promotion. A run repeated
//! with the same operation re-reads the fence and promotion receipts. Once
//! its step-11 row exists the base may carry new salts and traffic, so a
//! repeat closes nothing: it reads the fence and the promotion back, proves
//! 3a again from that row's moment, repeats 5a, opens ingestion and the
//! rotator again and finishes 11a. The step-3 row pins `started_at`: a
//! repeat with another one is refused, and so is any repeat after the
//! closing `done` row, written once the API opened.

mod journal;
mod run;

#[cfg(test)]
mod tests;

pub use crate::restore::cp_failover::FailoverProgress;
pub use journal::JournalLogin;
pub use run::run;

use crate::restore::core::matrix::Admission;
use crate::restore::core::promote_actor::{FenceReceipt, PromotionReceipt};
use crate::restore::cp_failover::reconcile::{
    Mode, ReconcileError, ReconcileOptions, ReconcileSummary, VoidKey,
};
use crate::restore::cp_failover::{
    BillingRelease, Failover, FailoverError, MaintenanceJob, Quarantined, Reapplied, RestoreMode,
};
use chrono::{DateTime, Utc};
use metrilark_storage::lifecycle_copy::CopyHistory;
use serde_json::Value;
use std::future::Future;
use thiserror::Error;
use uuid::Uuid;

/// A port refused or failed; a static code, never a host name or a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortError(pub &'static str);

/// ADR-0001 §4 steps 1–2, as the operator's checks found them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailureEvidence {
    /// External heartbeat, the provider's status and the public address all
    /// say the primary is gone, not only WireGuard.
    pub confirmed_externally: bool,
    /// The primary disappeared with a degradation window open: promote
    /// loses the events acknowledged in it.
    pub degradation_window_open: bool,
}

/// The local promotion of the journal and the control plane (ADR-0001 §4
/// step 4): the journal's receipt and the control plane as the actor read
/// it after `pg_ctl promote`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Promoted {
    pub journal: PromotionReceipt,
    pub control_plane_in_recovery: bool,
}

/// The hosts: provider fencing, the local actor and the services.
pub trait Hosts {
    /// Every host step of the run has its adapter; checked before any call.
    fn ready(&self) -> Result<(), PortError>;
    /// ADR-0001 §4 steps 1–2.
    fn failure(&mut self) -> impl Future<Output = Result<FailureEvidence, PortError>> + Send;
    /// Step 1: API and ingestion answer 503; the worker, the day builder,
    /// deletion, retention and the salt rotator stop.
    fn close(&mut self) -> impl Future<Output = Result<(), PortError>> + Send;
    /// ADR-0001 §4 step 3: Tang, firewall, WireGuard peer, the `ingest.` A
    /// record, power. The receipt names this operation.
    fn fence(
        &mut self,
        operation: Uuid,
    ) -> impl Future<Output = Result<FenceReceipt, PortError>> + Send;
    /// ADR-0001 §4 step 4: consume, drain, then one local promotion of the
    /// journal and the control plane behind the fence.
    fn promote(
        &mut self,
        operation: Uuid,
        fence: &FenceReceipt,
    ) -> impl Future<Output = Result<Promoted, PortError>> + Send;
    /// Step 10: the exit code of `api billing-reconcile --since`.
    fn billing_reconcile(
        &mut self,
        since: DateTime<Utc>,
    ) -> impl Future<Output = Result<i32, PortError>> + Send;
    /// Step 11, first half: ingestion №2 on the local primary.
    fn open_ingest(&mut self) -> impl Future<Output = Result<(), PortError>> + Send;
    /// Step 11, second half.
    fn start_salt_rotator(&mut self) -> impl Future<Output = Result<(), PortError>> + Send;
    /// Step 11a: the cabinet API opens and its cache is dropped.
    fn open_api(&mut self) -> impl Future<Output = Result<(), PortError>> + Send;
}

/// journal-pg after promotion, as the journal's `failover` login.
pub trait Journal {
    /// The hand-off of steps 7–9 has its adapter; checked before any call.
    fn ready(&self) -> Result<(), PortError>;
    /// Step 1: `journal_meta.maint_paused_at`; `true` when this call paused.
    fn pause_maintenance(
        &mut self,
        reason: &str,
    ) -> impl Future<Output = Result<bool, PortError>> + Send;
    /// `journal_cursor.registry_seq`: reconcile numbers end above it.
    fn registry_seq(&mut self) -> impl Future<Output = Result<i64, PortError>> + Send;
    /// Steps 7–9 and the final seed (ADR-0008 п. 14): reserve, the CP
    /// ledger CAS and readback, mirrors, publish, the ledger restore. The
    /// restore matrix decides whether admission may open at all.
    fn hand_off(
        &mut self,
        operation: Uuid,
        promoted: &PromotionReceipt,
    ) -> impl Future<Output = Result<Admission, PortError>> + Send;
}

/// The `cp_failover` steps the run needs; [`Failover`] is the real one.
pub trait ControlPlane {
    /// How far this operation got, from its own rows.
    fn progress(&self) -> impl Future<Output = Result<FailoverProgress, FailoverError>> + Send;
    /// `salt_restore_check(opened_at)`: `false` when a salt older than the
    /// moment of step 3a exists.
    fn salt_check_since(
        &self,
        opened_at: DateTime<Utc>,
    ) -> impl Future<Output = Result<bool, FailoverError>> + Send;
    fn record(
        &self,
        step: &str,
        details: Value,
    ) -> impl Future<Output = Result<(), FailoverError>> + Send;
    fn salt_check(&self) -> impl Future<Output = Result<(), FailoverError>> + Send;
    fn pause_for_restore(
        &self,
        reason: &str,
    ) -> impl Future<Output = Result<Vec<&'static str>, FailoverError>> + Send;
    fn pause_runner(
        &self,
        reason: &str,
    ) -> impl Future<Output = Result<bool, FailoverError>> + Send;
    /// `purge_after` of every scheduled deletion to at least now + 72 h.
    fn defer_purge(&self) -> impl Future<Output = Result<u64, FailoverError>> + Send;
    fn reconcile(
        &self,
        copy: &dyn CopyHistory,
        journal_registry_seq: i64,
    ) -> impl Future<Output = Result<ReconcileSummary, ReconcileError>> + Send;
    fn reapply_accounts(
        &self,
        restored_at: DateTime<Utc>,
    ) -> impl Future<Output = Result<Reapplied, FailoverError>> + Send;
    fn shred_keys(&self) -> impl Future<Output = Result<i64, FailoverError>> + Send;
    fn quarantine(
        &self,
        started_at: DateTime<Utc>,
    ) -> impl Future<Output = Result<Quarantined, FailoverError>> + Send;
    fn release_billing(
        &self,
        exit_code: i32,
    ) -> impl Future<Output = Result<BillingRelease, FailoverError>> + Send;
    fn open_cabinet(
        &self,
        since: DateTime<Utc>,
    ) -> impl Future<Output = Result<(), FailoverError>> + Send;
}

impl ControlPlane for Failover {
    async fn progress(&self) -> Result<FailoverProgress, FailoverError> {
        self.failover_progress().await
    }

    async fn salt_check_since(&self, opened_at: DateTime<Utc>) -> Result<bool, FailoverError> {
        Failover::salt_check_since(self, opened_at).await
    }

    async fn record(&self, step: &str, details: Value) -> Result<(), FailoverError> {
        self.record_step(step, details).await
    }

    async fn salt_check(&self) -> Result<(), FailoverError> {
        Failover::salt_check(self).await
    }

    async fn pause_for_restore(&self, reason: &str) -> Result<Vec<&'static str>, FailoverError> {
        Failover::pause_for_restore(self, reason).await
    }

    async fn pause_runner(&self, reason: &str) -> Result<bool, FailoverError> {
        self.pause(MaintenanceJob::DeletionRunner, reason).await
    }

    async fn defer_purge(&self) -> Result<u64, FailoverError> {
        Failover::defer_purge(self).await
    }

    async fn reconcile(
        &self,
        copy: &dyn CopyHistory,
        journal_registry_seq: i64,
    ) -> Result<ReconcileSummary, ReconcileError> {
        let options = ReconcileOptions {
            mode: Mode::Promote,
            confirm: false,
            deferred: false,
            journal_registry_seq,
        };
        Failover::reconcile(self, copy, &VoidKey::compiled(), options).await
    }

    async fn reapply_accounts(
        &self,
        restored_at: DateTime<Utc>,
    ) -> Result<Reapplied, FailoverError> {
        Failover::reapply_accounts(self, restored_at).await
    }

    async fn shred_keys(&self) -> Result<i64, FailoverError> {
        Failover::shred_keys(self).await
    }

    async fn quarantine(&self, started_at: DateTime<Utc>) -> Result<Quarantined, FailoverError> {
        Failover::quarantine(self, started_at).await
    }

    async fn release_billing(&self, exit_code: i32) -> Result<BillingRelease, FailoverError> {
        Failover::release_billing(self, exit_code).await
    }

    async fn open_cabinet(&self, since: DateTime<Utc>) -> Result<(), FailoverError> {
        Failover::open_cabinet(self, RestoreMode::Promote, since).await
    }
}

/// One failover, as the operator started it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailoverPlan {
    /// Stable across repeats: the fence and promotion receipts carry it.
    pub operation: Uuid,
    /// When the failover began: letters queued before it are cancelled and
    /// the provider is asked about everything since 24 h before it.
    pub started_at: DateTime<Utc>,
    pub reason: String,
    /// The operator accepts the loss of an open degradation window
    /// (ADR-0001 §4 step 2: the primary cannot come back in time).
    pub accept_degradation_loss: bool,
}

/// How the registry step went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryStep {
    Reconciled(ReconcileSummary),
    /// The copy did not answer: promote does not wait for it, the deletion
    /// runner stays paused until `registry reconcile --deferred`.
    Deferred(&'static str),
}

/// How a run ended well.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailoverDone {
    /// Every step ran in this run.
    Completed(Box<FailoverOutcome>),
    /// An earlier run of the operation reached step 11; this one read the
    /// fence and the promotion back, proved 3a again, repeated 5a and
    /// finished 11 and 11a.
    Resumed { shredded: i64 },
}

/// What a finished failover did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailoverOutcome {
    pub registry: RegistryStep,
    pub reapplied: Reapplied,
    pub shredded: i64,
    pub quarantined: Quarantined,
    pub billing: BillingRelease,
}

/// Where and why a run stopped. `Refused` is a precondition or a proof that
/// did not hold; `Failed` is a step that could not be carried out.
#[derive(Debug, Clone, Copy, Error, PartialEq, Eq)]
pub enum FailoverRunError {
    #[error("failover refused at step {step}: {code}")]
    Refused {
        step: &'static str,
        code: &'static str,
    },
    #[error("failover step {step} failed: {code}")]
    Failed {
        step: &'static str,
        code: &'static str,
    },
}

impl FailoverRunError {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Refused { code, .. } | Self::Failed { code, .. } => code,
        }
    }

    pub const fn step(self) -> &'static str {
        match self {
            Self::Refused { step, .. } | Self::Failed { step, .. } => step,
        }
    }
}

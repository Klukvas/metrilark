//! The order of `metrilark failover` with fake hosts, journal and control
//! plane: one shared log of calls, so every assertion is about order.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;
use crate::restore::core::host_record::Slot;
use metrilark_storage::lifecycle_copy::{HistoryFuture, HistoryPrefix};
use std::sync::{Arc, Mutex};

type Log = Arc<Mutex<Vec<String>>>;

fn note(log: &Log, entry: &str) {
    log.lock().expect("log").push(entry.to_owned());
}

fn operation() -> Uuid {
    Uuid::from_u128(7)
}

/// One instant for every plan: a repeat is refused when it moves.
fn started_at() -> DateTime<Utc> {
    DateTime::from_timestamp(1_797_580_800, 0).expect("2026-12-18")
}

fn plan() -> FailoverPlan {
    FailoverPlan {
        operation: operation(),
        started_at: started_at(),
        reason: "failover drill".to_owned(),
        accept_degradation_loss: false,
    }
}

fn receipt(operation: Uuid) -> PromotionReceipt {
    PromotionReceipt {
        operation,
        assignment: Uuid::from_u128(1),
        dataset: Uuid::from_u128(2),
        parent_generation: 3,
        parent_activation: Uuid::from_u128(4),
        slot: Slot::B,
        target_incarnation: Uuid::from_u128(5),
        system_identifier: 42,
        parent_timeline: 1,
        child_timeline: 2,
        fork_lsn: "0/3000000".to_owned(),
    }
}

struct FakeHosts {
    log: Log,
    wired: bool,
    evidence: FailureEvidence,
    fence_operation: Uuid,
    promoted: Promoted,
    billing_exit: i32,
}

impl FakeHosts {
    fn new(log: &Log) -> Self {
        Self {
            log: log.clone(),
            wired: true,
            evidence: FailureEvidence {
                confirmed_externally: true,
                degradation_window_open: false,
            },
            fence_operation: operation(),
            promoted: Promoted {
                journal: receipt(operation()),
                control_plane_in_recovery: false,
            },
            billing_exit: 0,
        }
    }
}

impl Hosts for FakeHosts {
    fn ready(&self) -> Result<(), PortError> {
        if self.wired {
            Ok(())
        } else {
            Err(PortError("failover_hosts_adapter_missing"))
        }
    }

    async fn failure(&mut self) -> Result<FailureEvidence, PortError> {
        note(&self.log, "hosts:failure");
        Ok(self.evidence)
    }

    async fn close(&mut self) -> Result<(), PortError> {
        note(&self.log, "hosts:close");
        Ok(())
    }

    async fn fence(&mut self, _operation: Uuid) -> Result<FenceReceipt, PortError> {
        note(&self.log, "hosts:fence");
        Ok(FenceReceipt {
            operation: self.fence_operation,
            fenced_slot: Slot::A,
            fenced_activation: Uuid::from_u128(4),
        })
    }

    async fn promote(
        &mut self,
        _operation: Uuid,
        _fence: &FenceReceipt,
    ) -> Result<Promoted, PortError> {
        note(&self.log, "hosts:promote");
        Ok(self.promoted.clone())
    }

    async fn billing_reconcile(&mut self, _since: DateTime<Utc>) -> Result<i32, PortError> {
        note(&self.log, "hosts:billing");
        Ok(self.billing_exit)
    }

    async fn open_ingest(&mut self) -> Result<(), PortError> {
        note(&self.log, "hosts:open_ingest");
        Ok(())
    }

    async fn start_salt_rotator(&mut self) -> Result<(), PortError> {
        note(&self.log, "hosts:salt_rotator");
        Ok(())
    }

    async fn open_api(&mut self) -> Result<(), PortError> {
        note(&self.log, "hosts:open_api");
        Ok(())
    }
}

struct FakeJournal {
    log: Log,
    wired: bool,
    admission: Admission,
}

impl Journal for FakeJournal {
    fn ready(&self) -> Result<(), PortError> {
        if self.wired {
            Ok(())
        } else {
            Err(PortError("journal_handoff_adapter_missing"))
        }
    }

    async fn pause_maintenance(&mut self, _reason: &str) -> Result<bool, PortError> {
        note(&self.log, "journal:pause");
        Ok(true)
    }

    async fn registry_seq(&mut self) -> Result<i64, PortError> {
        note(&self.log, "journal:registry_seq");
        Ok(40)
    }

    async fn hand_off(
        &mut self,
        operation: Uuid,
        promoted: &PromotionReceipt,
    ) -> Result<Admission, PortError> {
        assert_eq!(promoted.operation, operation);
        note(&self.log, "journal:hand_off");
        Ok(self.admission)
    }
}

struct FakeControlPlane {
    log: Log,
    salt_planted: bool,
    copy: Result<(), &'static str>,
    sole_owner: bool,
    progress: FailoverProgress,
    salt_since_clean: bool,
}

impl ControlPlane for FakeControlPlane {
    async fn progress(&self) -> Result<FailoverProgress, FailoverError> {
        note(&self.log, "cp:progress");
        Ok(self.progress)
    }

    async fn salt_check_since(&self, _opened_at: DateTime<Utc>) -> Result<bool, FailoverError> {
        note(&self.log, "cp:salt_since");
        Ok(self.salt_since_clean)
    }

    async fn record(&self, step: &str, _details: Value) -> Result<(), FailoverError> {
        note(&self.log, &format!("cp:row {step}"));
        Ok(())
    }

    async fn salt_check(&self) -> Result<(), FailoverError> {
        note(&self.log, "cp:row 3a");
        if self.salt_planted {
            Err(FailoverError("salt_check_failed"))
        } else {
            Ok(())
        }
    }

    async fn pause_for_restore(&self, _reason: &str) -> Result<Vec<&'static str>, FailoverError> {
        note(&self.log, "cp:pauses");
        Ok(vec!["all"])
    }

    async fn pause_runner(&self, _reason: &str) -> Result<bool, FailoverError> {
        note(&self.log, "cp:pause_runner");
        Ok(true)
    }

    async fn defer_purge(&self) -> Result<u64, FailoverError> {
        note(&self.log, "cp:defer_purge");
        Ok(2)
    }

    async fn reconcile(
        &self,
        _copy: &dyn CopyHistory,
        journal_registry_seq: i64,
    ) -> Result<ReconcileSummary, ReconcileError> {
        assert_eq!(journal_registry_seq, 40);
        note(&self.log, "cp:reconcile");
        self.copy
            .map(|()| ReconcileSummary::default())
            .map_err(ReconcileError)
    }

    async fn reapply_accounts(
        &self,
        _restored_at: DateTime<Utc>,
    ) -> Result<Reapplied, FailoverError> {
        note(&self.log, "cp:auth");
        Ok(Reapplied {
            ownerless_organizations: if self.sole_owner {
                vec![Uuid::from_u128(11)]
            } else {
                Vec::new()
            },
            ..Reapplied::default()
        })
    }

    async fn shred_keys(&self) -> Result<i64, FailoverError> {
        note(&self.log, "cp:shred");
        Ok(1)
    }

    async fn quarantine(&self, _started_at: DateTime<Utc>) -> Result<Quarantined, FailoverError> {
        note(&self.log, "cp:quarantine");
        Ok(Quarantined::default())
    }

    async fn release_billing(&self, exit_code: i32) -> Result<BillingRelease, FailoverError> {
        note(&self.log, "cp:billing");
        Ok(BillingRelease {
            reconciled: exit_code == 0,
            ..BillingRelease::default()
        })
    }

    async fn open_cabinet(&self, _since: DateTime<Utc>) -> Result<(), FailoverError> {
        note(&self.log, "cp:row 11a");
        Ok(())
    }
}

#[derive(Debug)]
struct NoCopy;

impl CopyHistory for NoCopy {
    fn read_first(&self, _prefix: HistoryPrefix) -> HistoryFuture<'_> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

struct Stand {
    log: Log,
    hosts: FakeHosts,
    journal: FakeJournal,
    control_plane: FakeControlPlane,
}

impl Stand {
    fn new() -> Self {
        let log = Log::default();
        Self {
            hosts: FakeHosts::new(&log),
            journal: FakeJournal {
                log: log.clone(),
                wired: true,
                admission: Admission::AfterSeed,
            },
            control_plane: FakeControlPlane {
                log: log.clone(),
                salt_planted: false,
                copy: Ok(()),
                sole_owner: false,
                progress: FailoverProgress::default(),
                salt_since_clean: true,
            },
            log,
        }
    }

    fn run(&mut self, plan: &FailoverPlan) -> Result<FailoverOutcome, FailoverRunError> {
        match self.repeat(plan)? {
            FailoverDone::Completed(outcome) => Ok(*outcome),
            FailoverDone::Resumed { .. } => panic!("a fresh run resumed"),
        }
    }

    fn repeat(&mut self, plan: &FailoverPlan) -> Result<FailoverDone, FailoverRunError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        runtime.block_on(run(
            plan,
            &mut self.hosts,
            &mut self.journal,
            &self.control_plane,
            &NoCopy,
        ))
    }

    fn calls(&self) -> Vec<String> {
        self.log.lock().expect("log").clone()
    }

    fn opened_anything(&self) -> bool {
        self.calls()
            .iter()
            .any(|call| call.starts_with("hosts:open") || call == "hosts:salt_rotator")
    }
}

#[test]
fn failover_runs_adr_0001_order_from_fence_to_cabinet() {
    let mut stand = Stand::new();
    let outcome = stand.run(&plan()).expect("failover");
    assert_eq!(
        stand.calls(),
        [
            "cp:progress",
            "hosts:failure",
            "hosts:close",
            "hosts:fence",
            "hosts:promote",
            "cp:row 3a",
            "cp:row 3",
            "cp:pauses",
            "journal:pause",
            "journal:registry_seq",
            "cp:reconcile",
            "cp:row 4",
            "cp:auth",
            "cp:shred",
            "cp:quarantine",
            "journal:hand_off",
            "cp:row 8",
            "hosts:billing",
            "cp:billing",
            "cp:row 11",
            "hosts:open_ingest",
            "hosts:salt_rotator",
            "cp:row 11a",
            "hosts:open_api",
            "cp:row done",
        ]
    );
    assert!(matches!(outcome.registry, RegistryStep::Reconciled(_)));
    assert!(outcome.billing.reconciled);
}

#[test]
fn unconfirmed_failure_or_open_window_closes_nothing() {
    let mut stand = Stand::new();
    stand.hosts.evidence.confirmed_externally = false;
    let error = stand.run(&plan()).expect_err("unconfirmed");
    assert_eq!(error.code(), "failure_not_confirmed");
    assert_eq!(stand.calls(), ["cp:progress", "hosts:failure"]);

    let mut stand = Stand::new();
    stand.hosts.evidence.degradation_window_open = true;
    let error = stand.run(&plan()).expect_err("open window");
    assert_eq!(error.code(), "degradation_window_open");
    assert_eq!(stand.calls(), ["cp:progress", "hosts:failure"]);

    let mut stand = Stand::new();
    stand.hosts.evidence.degradation_window_open = true;
    let accepted = FailoverPlan {
        accept_degradation_loss: true,
        ..plan()
    };
    stand.run(&accepted).expect("loss accepted by the operator");
}

#[test]
fn promote_without_this_operations_fence_is_refused() {
    let mut stand = Stand::new();
    stand.hosts.fence_operation = Uuid::from_u128(99);
    let error = stand.run(&plan()).expect_err("foreign fence");
    assert_eq!(
        error,
        FailoverRunError::Refused {
            step: "3",
            code: "no_fence"
        }
    );
    assert!(!stand.calls().contains(&"hosts:promote".to_owned()));
}

#[test]
fn unproven_promotion_writes_nothing() {
    let mut stand = Stand::new();
    stand.hosts.promoted.control_plane_in_recovery = true;
    let error = stand.run(&plan()).expect_err("replica");
    assert_eq!(error.code(), "control_plane_not_promoted");
    assert!(!stand.calls().iter().any(|call| call.starts_with("cp:row")));

    let mut stand = Stand::new();
    stand.hosts.promoted.journal = receipt(Uuid::from_u128(99));
    let error = stand.run(&plan()).expect_err("foreign receipt");
    assert_eq!(error.code(), "promotion_receipt_foreign");
    assert!(!stand.calls().iter().any(|call| call.starts_with("cp:row")));
}

#[test]
fn planted_salt_stops_at_3a_before_ingest_opens() {
    let mut stand = Stand::new();
    stand.control_plane.salt_planted = true;
    let error = stand.run(&plan()).expect_err("salt");
    assert_eq!(
        error,
        FailoverRunError::Refused {
            step: "3a",
            code: "salt_check_failed"
        }
    );
    // The fence and the promotion are on record even though 3a refused.
    assert!(
        stand
            .calls()
            .ends_with(&["cp:row 3a".to_owned(), "cp:row 3".to_owned()])
    );
    assert!(!stand.opened_anything());
}

#[test]
fn unreachable_copy_defers_reconcile_and_keeps_the_runner_paused() {
    let mut stand = Stand::new();
    stand.control_plane.copy = Err("lifecycle_copy_unreachable");
    let outcome = stand.run(&plan()).expect("promote does not wait");
    assert_eq!(
        outcome.registry,
        RegistryStep::Deferred("lifecycle_copy_unreachable")
    );
    let calls = stand.calls();
    let position = |name: &str| calls.iter().position(|call| call == name).expect(name);
    assert!(position("cp:pause_runner") < position("cp:defer_purge"));
    assert!(position("cp:defer_purge") < position("cp:row 4"));
    assert!(position("cp:row 4") < position("cp:shred"));
    assert!(calls.contains(&"hosts:open_api".to_owned()));
}

#[test]
fn refused_copy_stops_the_run() {
    let mut stand = Stand::new();
    stand.control_plane.copy = Err("lifecycle_copy_auth");
    let error = stand.run(&plan()).expect_err("refused copy");
    assert_eq!(
        error,
        FailoverRunError::Failed {
            step: "4",
            code: "lifecycle_copy_auth"
        }
    );
    assert!(!stand.calls().contains(&"cp:shred".to_owned()));
    assert!(!stand.opened_anything());
}

#[test]
fn closed_admission_opens_neither_ingestion_nor_cabinet() {
    let mut stand = Stand::new();
    stand.journal.admission = Admission::Closed;
    let error = stand.run(&plan()).expect_err("incomplete");
    assert_eq!(error.code(), "admission_closed");
    assert_eq!(stand.calls().last().map(String::as_str), Some("cp:row 8"));
    assert!(!stand.opened_anything());
}

#[test]
fn provider_down_keeps_billing_closed_and_opens_the_rest() {
    let mut stand = Stand::new();
    stand.hosts.billing_exit = 75;
    let outcome = stand.run(&plan()).expect("failover");
    assert!(!outcome.billing.reconciled);
    assert!(stand.calls().contains(&"hosts:open_api".to_owned()));
}

#[test]
fn unwired_adapters_refuse_before_any_host_or_control_plane_call() {
    let mut stand = Stand::new();
    stand.journal.wired = false;
    let error = stand.run(&plan()).expect_err("hand-off unwired");
    assert_eq!(
        error,
        FailoverRunError::Failed {
            step: "pre",
            code: "journal_handoff_adapter_missing"
        }
    );
    assert!(stand.calls().is_empty(), "{:?}", stand.calls());

    let mut stand = Stand::new();
    stand.hosts.wired = false;
    let error = stand.run(&plan()).expect_err("hosts unwired");
    assert_eq!(error.code(), "failover_hosts_adapter_missing");
    assert!(stand.calls().is_empty(), "{:?}", stand.calls());
}

#[test]
fn sole_owner_is_alerted_after_reapply_and_does_not_stop_recovery() {
    let mut stand = Stand::new();
    stand.control_plane.sole_owner = true;
    let outcome = stand.run(&plan()).expect("failover");
    assert_eq!(
        outcome.reapplied.ownerless_organizations,
        [Uuid::from_u128(11)]
    );
    assert!(stand.calls().contains(&"cp:shred".to_owned()));
}

fn opened_before() -> FailoverProgress {
    FailoverProgress {
        started_at: Some(started_at()),
        salt_checked_at: Some(Utc::now() - chrono::Duration::minutes(4)),
        opening: true,
        ..FailoverProgress::default()
    }
}

const READ_BACK: [&str; 3] = ["cp:progress", "hosts:fence", "hosts:promote"];

#[test]
fn repeat_after_step_11_reads_the_fence_back_closes_nothing_and_finishes() {
    let mut stand = Stand::new();
    stand.control_plane.progress = opened_before();
    let done = stand.repeat(&plan()).expect("resume");
    assert_eq!(done, FailoverDone::Resumed { shredded: 1 });
    assert_eq!(
        stand.calls(),
        [
            "cp:progress",
            "hosts:fence",
            "hosts:promote",
            "cp:salt_since",
            "cp:shred",
            "hosts:open_ingest",
            "hosts:salt_rotator",
            "cp:row 11a",
            "hosts:open_api",
            "cp:row done",
        ]
    );
}

#[test]
fn repeat_after_step_11_with_an_old_salt_or_no_3a_opens_nothing() {
    let mut stand = Stand::new();
    stand.control_plane.progress = opened_before();
    stand.control_plane.salt_since_clean = false;
    let error = stand.repeat(&plan()).expect_err("salt older than 3a");
    assert_eq!(error.code(), "salt_check_failed");
    assert_eq!(stand.calls(), [&READ_BACK[..], &["cp:salt_since"]].concat());

    let mut stand = Stand::new();
    stand.control_plane.progress = FailoverProgress {
        salt_checked_at: None,
        ..opened_before()
    };
    let error = stand.repeat(&plan()).expect_err("no passed 3a");
    assert_eq!(error.code(), "salt_step_missing");
    assert_eq!(stand.calls(), READ_BACK);
}

#[test]
fn step_11_row_without_this_operations_fence_or_promotion_opens_nothing() {
    let mut stand = Stand::new();
    stand.control_plane.progress = opened_before();
    stand.hosts.fence_operation = Uuid::from_u128(99);
    let error = stand.repeat(&plan()).expect_err("foreign fence");
    assert_eq!(
        error,
        FailoverRunError::Refused {
            step: "3",
            code: "no_fence"
        }
    );
    assert_eq!(stand.calls(), ["cp:progress", "hosts:fence"]);
    assert!(!stand.opened_anything());

    let mut stand = Stand::new();
    stand.control_plane.progress = opened_before();
    stand.hosts.promoted.control_plane_in_recovery = true;
    let error = stand.repeat(&plan()).expect_err("hand-made replica");
    assert_eq!(error.code(), "control_plane_not_promoted");
    assert_eq!(stand.calls(), READ_BACK);
    assert!(!stand.opened_anything());

    let mut stand = Stand::new();
    stand.control_plane.progress = opened_before();
    stand.hosts.promoted.journal.operation = Uuid::from_u128(99);
    let error = stand
        .repeat(&plan())
        .expect_err("another operation's promotion");
    assert_eq!(error.code(), "promotion_receipt_foreign");
    assert!(!stand.opened_anything());
}

#[test]
fn step_11_row_without_a_pinned_started_at_opens_nothing() {
    let mut stand = Stand::new();
    stand.control_plane.progress = FailoverProgress {
        started_at: None,
        ..opened_before()
    };
    let error = stand.repeat(&plan()).expect_err("no step-3 row");
    assert_eq!(
        error,
        FailoverRunError::Refused {
            step: "pre",
            code: "started_at_unpinned"
        }
    );
    assert_eq!(stand.calls(), ["cp:progress"]);
}

#[test]
fn reused_operation_of_a_finished_failover_is_refused() {
    let mut stand = Stand::new();
    stand.control_plane.progress = FailoverProgress {
        finished: true,
        ..opened_before()
    };
    let error = stand.repeat(&plan()).expect_err("finished");
    assert_eq!(
        error,
        FailoverRunError::Refused {
            step: "pre",
            code: "failover_already_finished"
        }
    );
    assert_eq!(stand.calls(), ["cp:progress"]);
    assert!(!stand.opened_anything());
}

#[test]
fn repeat_with_another_started_at_is_refused_before_any_step() {
    let plan = plan();
    let mut stand = Stand::new();
    stand.control_plane.progress = FailoverProgress {
        started_at: Some(plan.started_at - chrono::Duration::minutes(1)),
        ..FailoverProgress::default()
    };
    let error = stand.repeat(&plan).expect_err("moved started_at");
    assert_eq!(
        error,
        FailoverRunError::Refused {
            step: "pre",
            code: "started_at_mismatch"
        }
    );
    assert_eq!(stand.calls(), ["cp:progress"]);

    let mut stand = Stand::new();
    stand.control_plane.progress = FailoverProgress {
        started_at: Some(plan.started_at),
        ..FailoverProgress::default()
    };
    stand.run(&plan).expect("the pinned started_at repeats");
}

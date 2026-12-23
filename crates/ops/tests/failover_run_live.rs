//! 4-08 S18: `metrilark failover` on a live migrated control plane
//! (`scripts/ci.sh --only integration`) under the real `cp_failover` login.
//! The hosts and the journal are fakes that log their calls: the promotion
//! itself is the S19 adapter's, this proves what the control plane sees and
//! when ingestion and the cabinet open relative to it.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;
#[path = "restore_step9_live/archive_replay.rs"]
mod replay;

use chrono::{DateTime, Duration, Utc};
use fixture::Database;
use metrilark_ops::failover::{
    FailoverDone, FailoverPlan, FailoverRunError, FailureEvidence, Hosts, Journal, PortError,
    Promoted, RegistryStep, run,
};
use metrilark_ops::restore::core::host_record::Slot;
use metrilark_ops::restore::core::matrix::Admission;
use metrilark_ops::restore::core::promote_actor::{FenceReceipt, PromotionReceipt};
use metrilark_ops::restore::cp_failover::Failover;
use metrilark_storage::lifecycle_copy::{
    CopyError, CopyEvent, CopyHistory, FirstObject, HistoryFuture, HistoryPrefix, RegistryEntry,
};
use serde_json::Value;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

type Calls = Arc<Mutex<Vec<&'static str>>>;

fn variable(key: &str) -> Option<String> {
    std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok()
}

/// `cp_failover` logs in for real with the superuser's password.
async fn cp_failover(db: &PgPool, operation: Uuid) -> Failover {
    Failover::for_failover(cp_failover_pool(db).await, operation)
}

async fn cp_failover_pool(db: &PgPool) -> PgPool {
    let password = variable("PASSWORD").expect("METRILARK__CONTROL_DB__PASSWORD");
    fixture::set_login_password("cp_failover").await;
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .expect("database");
    let options = PgConnectOptions::new()
        .host(&variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()))
        .port(variable("PORT").map_or(5432, |port| port.parse().expect("port")))
        .username("cp_failover")
        .password(&password)
        .database(&database);
    PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("cp_failover pool")
}

fn plan(operation: Uuid) -> FailoverPlan {
    FailoverPlan {
        operation,
        started_at: Utc::now() - Duration::minutes(5),
        reason: "failover drill".to_owned(),
        accept_degradation_loss: false,
    }
}

/// The promoted node as the S19 adapter would report it.
struct FakeHosts {
    calls: Calls,
}

impl FakeHosts {
    fn note(&self, call: &'static str) {
        self.calls.lock().unwrap().push(call);
    }
}

impl Hosts for FakeHosts {
    fn ready(&self) -> Result<(), PortError> {
        Ok(())
    }

    async fn failure(&mut self) -> Result<FailureEvidence, PortError> {
        self.note("failure");
        Ok(FailureEvidence {
            confirmed_externally: true,
            degradation_window_open: false,
        })
    }

    async fn close(&mut self) -> Result<(), PortError> {
        self.note("close");
        Ok(())
    }

    async fn fence(&mut self, operation: Uuid) -> Result<FenceReceipt, PortError> {
        self.note("fence");
        Ok(FenceReceipt {
            operation,
            fenced_slot: Slot::A,
            fenced_activation: Uuid::new_v4(),
        })
    }

    async fn promote(
        &mut self,
        operation: Uuid,
        _fence: &FenceReceipt,
    ) -> Result<Promoted, PortError> {
        self.note("promote");
        Ok(Promoted {
            journal: PromotionReceipt {
                operation,
                assignment: Uuid::new_v4(),
                dataset: Uuid::new_v4(),
                parent_generation: 1,
                parent_activation: Uuid::new_v4(),
                slot: Slot::B,
                target_incarnation: Uuid::new_v4(),
                system_identifier: 7,
                parent_timeline: 1,
                child_timeline: 2,
                fork_lsn: "0/3000000".to_owned(),
            },
            control_plane_in_recovery: false,
        })
    }

    async fn billing_reconcile(&mut self, _since: DateTime<Utc>) -> Result<i32, PortError> {
        self.note("billing");
        Ok(0)
    }

    async fn open_ingest(&mut self) -> Result<(), PortError> {
        self.note("open_ingest");
        Ok(())
    }

    async fn start_salt_rotator(&mut self) -> Result<(), PortError> {
        self.note("salt_rotator");
        Ok(())
    }

    async fn open_api(&mut self) -> Result<(), PortError> {
        self.note("open_api");
        Ok(())
    }
}

struct FakeJournal {
    registry_seq: i64,
}

impl Journal for FakeJournal {
    fn ready(&self) -> Result<(), PortError> {
        Ok(())
    }

    async fn pause_maintenance(&mut self, _reason: &str) -> Result<bool, PortError> {
        Ok(true)
    }

    async fn registry_seq(&mut self) -> Result<i64, PortError> {
        Ok(self.registry_seq)
    }

    async fn hand_off(
        &mut self,
        _operation: Uuid,
        _promoted: &PromotionReceipt,
    ) -> Result<Admission, PortError> {
        Ok(Admission::AfterSeed)
    }
}

#[derive(Debug, Default)]
struct Copy(Vec<FirstObject>);

impl CopyHistory for Copy {
    fn read_first(&self, prefix: HistoryPrefix) -> HistoryFuture<'_> {
        let objects = self
            .0
            .iter()
            .filter(|object| prefix.holds(&object.key))
            .cloned()
            .collect();
        Box::pin(async move { Ok::<_, CopyError>(objects) })
    }
}

impl Copy {
    fn add(&mut self, key: String, body: Vec<u8>, stored_days_ago: i64) {
        self.0.push(FirstObject {
            key,
            last_modified: Utc::now() - Duration::days(stored_days_ago),
            body,
        });
    }

    /// The runner's fence of the project, which the replica lost in its lag.
    fn fence(&mut self, project: &Project, registry_seq: i64) {
        let job = Uuid::new_v4();
        let scheduled = CopyEvent {
            lifecycle_seq: registry_seq + 100,
            deletion_job_id: Some(job),
            target_kind: "project".to_owned(),
            target_id: project.id,
            event: "scheduled".to_owned(),
            at: Utc::now() - Duration::days(9),
        };
        self.add(scheduled.key(), scheduled.body(), 9);
        let entry = RegistryEntry {
            registry_seq,
            id: job,
            kind: "project".to_owned(),
            organization_id: Some(project.organization),
            project_id: Some(project.id),
            user_id: None,
            up_to_generation: None,
            key_name: None,
            fenced_at: Utc::now() - Duration::days(1),
        };
        self.add(entry.key(), entry.body(), 1);
    }
}

struct Project {
    id: Uuid,
    organization: Uuid,
    owner: Uuid,
}

/// An active organization with its owner and one active project, as the
/// promoted replica has it.
async fn project(db: &PgPool) -> Project {
    let owner: Uuid = sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,'Failover') RETURNING id",
    )
    .bind(format!("failover-{}@example.test", Uuid::new_v4().simple()))
    .fetch_one(db)
    .await
    .expect("user");
    let mut tx = db.begin().await.expect("seed tx");
    let organization: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name,created_by,trial_eligible) VALUES ('Failover',$1,true) RETURNING id",
    )
    .bind(owner)
    .fetch_one(&mut *tx)
    .await
    .expect("organization");
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(organization)
    .bind(owner)
    .execute(&mut *tx)
    .await
    .expect("owner");
    tx.commit().await.expect("seed commit");
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Site','UTC') RETURNING id",
    )
    .bind(organization)
    .fetch_one(db)
    .await
    .expect("project");
    Project {
        id,
        organization,
        owner,
    }
}

/// A ready export with its key, valid for another day.
async fn ready_export(db: &PgPool, project: &Project) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO public.export (organization_id,project_id,generation,requested_by,state,request,enc_identity,expires_at) \
         VALUES ($1,$2,1,$3,'ready','{}',$4,now() + interval '1 day') RETURNING id",
    )
    .bind(project.organization)
    .bind(project.id)
    .bind(project.owner)
    .bind(vec![7_u8; 32])
    .fetch_one(db)
    .await
    .expect("export")
}

async fn failover_rows(db: &PgPool) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT details FROM public.operator_event WHERE action='failover.run' AND actor_kind='operator' ORDER BY at,id",
    )
    .fetch_all(db)
    .await
    .expect("failover rows")
}

fn steps(rows: &[Value]) -> Vec<String> {
    rows.iter()
        .map(|row| row["step"].as_str().expect("step").to_owned())
        .collect()
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn failover_step_3a_detects_planted_salt() {
    let database = Database::new().await;
    let db = &database.admin;
    // A salt row on the promoted node: what an unlogged table must never
    // carry across a promotion (ADR-0005 п. 3, finding Q-19).
    sqlx::query(
        "INSERT INTO public.visitor_salt (timezone,local_date) VALUES ('UTC',current_date)",
    )
    .execute(db)
    .await
    .expect("planted salt");
    let operation = Uuid::new_v4();
    let failover = cp_failover(db, operation).await;
    let calls = Calls::default();
    let mut hosts = FakeHosts {
        calls: calls.clone(),
    };
    let error = run(
        &plan(operation),
        &mut hosts,
        &mut FakeJournal { registry_seq: 0 },
        &failover,
        &Copy::default(),
    )
    .await
    .expect_err("planted salt stops the failover");
    assert_eq!(
        error,
        FailoverRunError::Refused {
            step: "3a",
            code: "salt_check_failed"
        }
    );

    // 3a refused, and the fence and the promotion are on record after it.
    let rows = failover_rows(db).await;
    assert_eq!(steps(&rows), ["3a", "3"], "{rows:?}");
    assert_eq!(rows[0]["operation"], operation.to_string());
    assert_eq!(rows[1]["result"]["fenced_slot"], "slot_a");
    assert_eq!(rows[0]["result"]["passed"], false);
    assert_eq!(rows[0]["result"]["failed_check"], "visitor_salt_not_empty");
    let calls = calls.lock().unwrap().clone();
    assert_eq!(calls, ["failure", "close", "fence", "promote"]);
    let pauses: i64 = sqlx::query_scalar("SELECT count(*) FROM public.maintenance_pause")
        .fetch_one(db)
        .await
        .expect("pauses");
    assert_eq!(pauses, 0, "nothing after 3a ran");

    // The step-3 row pinned started_at: a repeat with another one would
    // cancel and resend the wrong letters, so it takes no step.
    let mut moved = plan(operation);
    moved.started_at -= Duration::minutes(1);
    let calls = Calls::default();
    let mut hosts = FakeHosts {
        calls: calls.clone(),
    };
    let error = run(
        &moved,
        &mut hosts,
        &mut FakeJournal { registry_seq: 0 },
        &failover,
        &Copy::default(),
    )
    .await
    .expect_err("moved started_at");
    assert_eq!(
        error,
        FailoverRunError::Refused {
            step: "pre",
            code: "started_at_mismatch"
        }
    );
    assert!(calls.lock().unwrap().is_empty());
    assert_eq!(failover_rows(db).await.len(), 2);
    failover.close().await;
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn promote_deleted_project_export_not_downloadable() {
    // The replica lost the fence in its lag: the project is active again
    // and its export still has a key. Reconcile brings the fence back, 5a
    // shreds the key, both before ingestion and the cabinet open.
    let database = Database::new().await;
    let db = &database.admin;
    let project = project(db).await;
    let export = ready_export(db, &project).await;
    let mut copy = Copy::default();
    copy.fence(&project, 40);
    let operation = Uuid::new_v4();
    let failover = cp_failover(db, operation).await;
    let calls = Calls::default();
    let mut hosts = FakeHosts {
        calls: calls.clone(),
    };
    let plan = plan(operation);
    let done = run(
        &plan,
        &mut hosts,
        &mut FakeJournal { registry_seq: 40 },
        &failover,
        &copy,
    )
    .await
    .expect("failover");
    let FailoverDone::Completed(outcome) = done else {
        panic!("a first run completes: {done:?}");
    };
    let RegistryStep::Reconciled(summary) = &outcome.registry else {
        panic!("the copy answered: {:?}", outcome.registry);
    };
    assert_eq!(summary.restored, 1);
    assert_eq!(outcome.shredded, 1);

    let (state, key): (String, Option<Vec<u8>>) =
        sqlx::query_as("SELECT state,enc_identity FROM public.export WHERE id=$1")
            .bind(export)
            .fetch_one(db)
            .await
            .expect("export row");
    // `downloadExport` answers 410 export_expired for an expired row, and
    // `export_open` has no key to give (storage/src/export/open.rs).
    assert_eq!(state, "expired");
    assert_eq!(key, None);
    let lifecycle: String =
        sqlx::query_scalar("SELECT lifecycle_state FROM public.project WHERE id=$1")
            .bind(project.id)
            .fetch_one(db)
            .await
            .expect("project state");
    assert_eq!(lifecycle, "deleting.fenced");

    let rows = failover_rows(db).await;
    assert_eq!(
        steps(&rows),
        [
            "3a", "3", "1", "4", "5", "5a", "6", "8", "10", "11", "11a", "done"
        ]
    );
    assert!(
        rows.iter()
            .all(|row| row["operation"] == operation.to_string())
    );
    assert_eq!(rows[5]["result"]["shredded"], 1);
    let calls = calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        [
            "failure",
            "close",
            "fence",
            "promote",
            "billing",
            "open_ingest",
            "salt_rotator",
            "open_api"
        ]
    );
    // Reports and exports stay closed until `restore verify` and step 16.
    let reports: i64 =
        sqlx::query_scalar("SELECT count(*) FROM public.maintenance_pause WHERE job='reports'")
            .fetch_one(db)
            .await
            .expect("reports pause");
    assert_eq!(reports, 1);

    // `restore verify` finds the failover's own step 3a (4-08 S18 review).
    let verify = Failover::new(cp_failover_pool(db).await);
    let salt = verify
        .salt_step(plan.started_at)
        .await
        .expect("salt step")
        .expect("the failover's 3a row");
    assert!(salt.passed);
    verify.close().await;

    // The finished operation is not resumed (re-review B1): nothing is
    // read back, closed or opened.
    let calls = Calls::default();
    let mut hosts = FakeHosts {
        calls: calls.clone(),
    };
    let error = run(
        &plan,
        &mut hosts,
        &mut FakeJournal { registry_seq: 40 },
        &failover,
        &copy,
    )
    .await
    .expect_err("finished");
    assert_eq!(error.code(), "failover_already_finished");
    assert!(calls.lock().unwrap().is_empty());

    // A run that died after its step-11 row, once the rotator wrote a salt:
    // the repeat reads the fence and the promotion back, closes nothing,
    // proves 3a from that row and finishes 11a.
    sqlx::query(
        "DELETE FROM public.operator_event WHERE action='failover.run' AND details->>'step' IN ('11a','done')",
    )
    .execute(db)
    .await
    .expect("a run that died after step 11");
    sqlx::query(
        "INSERT INTO public.visitor_salt (timezone,local_date) VALUES ('UTC',current_date)",
    )
    .execute(db)
    .await
    .expect("rotator salt");
    let calls = Calls::default();
    let mut hosts = FakeHosts {
        calls: calls.clone(),
    };
    let again = run(
        &plan,
        &mut hosts,
        &mut FakeJournal { registry_seq: 40 },
        &failover,
        &copy,
    )
    .await
    .expect("repeat");
    assert_eq!(again, FailoverDone::Resumed { shredded: 0 });
    assert_eq!(
        *calls.lock().unwrap(),
        [
            "fence",
            "promote",
            "open_ingest",
            "salt_rotator",
            "open_api"
        ]
    );
    let rows = failover_rows(db).await;
    assert_eq!(steps(&rows[10..]), ["5a", "11a", "done"]);
    failover.close().await;
}

/// The copy's store does not answer at all.
#[derive(Debug)]
struct Unreachable;

impl CopyHistory for Unreachable {
    fn read_first(&self, _prefix: HistoryPrefix) -> HistoryFuture<'_> {
        Box::pin(async { Err(CopyError::Unreachable) })
    }
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn promote_with_unreachable_copy_opens_and_keeps_deletions_waiting() {
    // ADR-0007 п. 11: promote does not wait for the copy; the API opens,
    // the deletion runner stays paused and scheduled purges move to +72 h.
    let database = Database::new().await;
    let db = &database.admin;
    let operation = Uuid::new_v4();
    let failover = cp_failover(db, operation).await;
    let calls = Calls::default();
    let mut hosts = FakeHosts {
        calls: calls.clone(),
    };
    let plan = plan(operation);
    let done = run(
        &plan,
        &mut hosts,
        &mut FakeJournal { registry_seq: 0 },
        &failover,
        &Unreachable,
    )
    .await
    .expect("promote goes on without the copy");
    let FailoverDone::Completed(outcome) = done else {
        panic!("a first run completes: {done:?}");
    };
    assert_eq!(
        outcome.registry,
        RegistryStep::Deferred("lifecycle_copy_unreachable")
    );
    let rows = failover_rows(db).await;
    let step_4 = rows.iter().find(|row| row["step"] == "4").expect("step 4");
    assert_eq!(step_4["result"]["deferred"], true);
    assert_eq!(step_4["result"]["purge_after_moved"], 0);
    let runner: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.maintenance_pause WHERE job='deletion_runner'",
    )
    .fetch_one(db)
    .await
    .expect("runner pause");
    assert_eq!(runner, 1);
    assert!(calls.lock().unwrap().contains(&"open_api"));
    assert_eq!(
        steps(&failover_rows(db).await).last().map(String::as_str),
        Some("done")
    );

    // The same operation again: finished, so nothing is read back, closed
    // or opened (re-review B1).
    let calls = Calls::default();
    let mut hosts = FakeHosts {
        calls: calls.clone(),
    };
    let error = run(
        &plan,
        &mut hosts,
        &mut FakeJournal { registry_seq: 0 },
        &failover,
        &Unreachable,
    )
    .await
    .expect_err("a finished operation is not resumed");
    assert_eq!(
        error,
        FailoverRunError::Refused {
            step: "pre",
            code: "failover_already_finished"
        }
    );
    assert!(calls.lock().unwrap().is_empty());
    failover.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn release_and_replay_require_the_latest_matching_evidence() {
    use metrilark_ops::restore::verify::{Check, Outcome, Report};
    use serde_json::json;
    let database = Database::new().await;
    let cp = Failover::new(cp_failover_pool(&database.admin).await);
    let start = Utc::now() - Duration::minutes(1);
    let before = replay::report("before_replay", "copy-a", start);
    assert!(cp.begin_mutation("13", json!({})).await.is_err());
    cp.pause_for_restore("restore drill").await.unwrap();
    cp.begin_mutation("12", replay::pending(&before))
        .await
        .unwrap()
        .finish(before)
        .await
        .unwrap();
    assert!(
        cp.ch_before_replay_done("copy-a", start, &replay::copy("copy-a"))
            .await
            .unwrap()
    );
    assert!(
        !cp.ch_before_replay_done(
            "copy-a",
            start - Duration::seconds(1),
            &replay::copy("copy-a")
        )
        .await
        .unwrap()
    );
    cp.record_step(
        "12",
        json!({"started_at":start,"phase":"before_replay","backup_id":"copy-b","complete":false}),
    )
    .await
    .unwrap();
    assert!(
        !cp.ch_before_replay_done("copy-a", start, &replay::copy("copy-a"))
            .await
            .unwrap()
    );
    assert!(cp.release(start, false).await.is_err());
    let mut report =
        Report::new(Check::ALL.map(|c| (c, Outcome::Passed(json!({})))).to_vec()).to_json();
    report["started_at"] = json!(start);

    assert!(cp.begin_verify(start).await.is_err());
    let retry = replay::report("before_replay", "copy-b", start);
    cp.begin_mutation("12", replay::pending(&retry))
        .await
        .unwrap()
        .finish(retry)
        .await
        .unwrap();
    assert!(cp.begin_verify(start).await.is_err());
    let after = replay::report("after_replay", "copy-b", start);
    let pin = after["sub_steps"][0]["details"]["manifest_sha256"].clone();
    cp.begin_mutation("12", replay::pending(&after))
        .await
        .unwrap()
        .finish(after)
        .await
        .unwrap();
    let interrupted = cp.begin_mutation("13", json!({})).await.unwrap();
    drop(interrupted);
    cp.record_step(
        "12",
        json!({"phase":"before_replay_preflight","complete":false}),
    )
    .await
    .unwrap();
    assert!(cp.begin_verify(start).await.is_err());
    cp.begin_mutation("13", json!({}))
        .await
        .unwrap()
        .finish(
            json!({"complete":true,"done":{"projects":0,"updated":0,"staging_floor":"unknown"}}),
        )
        .await
        .unwrap();
    let missing = cp.begin_verify(start).await.unwrap();
    assert!(cp.record_verify(missing, &mut report).await.is_err());
    let row = json!({"store":"ch","backup_id":"copy-b","objects":1});
    report["checks"][0]["details"] = json!({"copies":[row],"step12_manifest_sha256":pin});
    let mut swapped = report.clone();
    swapped["checks"][0]["details"]["step12_manifest_sha256"] = json!("42".repeat(32));
    swapped["checks"].as_array_mut().unwrap().swap(0, 1);
    let mut duplicate = report.clone();
    duplicate["checks"][0]["details"]["copies"] = json!([row, row]);
    let mut other = report.clone();
    other["checks"][0]["details"]["copies"][0]["backup_id"] = json!("copy-a");
    for mut invalid in [swapped, duplicate, other] {
        let attempt = cp.begin_verify(start).await.unwrap();
        assert!(cp.record_verify(attempt, &mut invalid).await.is_err());
    }
    let late = cp.begin_verify(start).await.unwrap();
    let fresh = cp.begin_verify(start).await.unwrap();
    assert!(cp.record_verify(late, &mut report).await.is_err());
    cp.record_verify(fresh, &mut report).await.unwrap();
    cp.require_verified(start).await.unwrap();
    assert!(
        cp.require_verified(start - Duration::seconds(1))
            .await
            .is_err()
    );
    let next = cp.begin_verify(start).await.unwrap();
    assert!(cp.require_verified(start).await.is_err());
    cp.record_step("12", json!({})).await.unwrap();
    assert!(cp.record_verify(next, &mut report).await.is_err());
    let next = cp.begin_verify(start).await.unwrap();
    cp.record_verify(next, &mut report).await.unwrap();
    cp.record_step("13", json!({})).await.unwrap();
    assert!(cp.require_verified(start).await.is_err());
    cp.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn restore_audit_preserves_attempt_phase_and_copy() {
    use serde_json::json;
    let database = Database::new().await;
    let cp = Failover::new(cp_failover_pool(&database.admin).await);
    let start = Utc::now() - Duration::minutes(1);
    cp.pause_for_restore("restore audit").await.unwrap();
    let hollow =
        json!({"started_at":start,"backup_id":"copy-a","phase":"before_replay","complete":true});
    assert!(
        cp.begin_mutation("12", hollow).await.is_err(),
        "empty replay report accepted"
    );
    let before = replay::report("before_replay", "copy-a", start);
    let last = async || {
        sqlx::query_scalar::<_,Value>("SELECT details->'result' FROM operator_event WHERE action='restore.run' ORDER BY id DESC LIMIT 1")
            .fetch_one(&database.admin).await.unwrap()
    };
    let guard = cp
        .begin_mutation("12", replay::pending(&before))
        .await
        .unwrap();
    let pending = last().await;
    assert_eq!(pending["pending"], true);
    assert_eq!(pending["complete"], false);
    assert!(
        !Uuid::parse_str(pending["attempt"].as_str().unwrap())
            .unwrap()
            .is_nil()
    );
    guard.finish(before.clone()).await.unwrap();
    let result = last().await;
    assert_eq!(result["attempt"], pending["attempt"]);
    assert!(result.get("pending").is_none());
    assert!(
        cp.ch_before_replay_done("copy-a", start, &replay::copy("copy-a"))
            .await
            .unwrap()
    );
    assert!(cp.record_step("12", before.clone()).await.is_err());
    assert!(
        cp.record_step("13", json!({"complete":true}))
            .await
            .is_err()
    );
    assert!(cp.record_step("14", result).await.is_err());
    for (field, wrong) in [
        ("phase", json!("after_replay")),
        ("phase", Value::Null),
        ("backup_id", json!("copy-b")),
        ("started_at", json!(start - Duration::seconds(1))),
        ("attempt", pending["attempt"].clone()),
        ("pending", json!(false)),
        ("complete", json!("true")),
    ] {
        let guard = cp
            .begin_mutation("12", replay::pending(&before))
            .await
            .unwrap();
        let marker = last().await;
        let mut bad = before.clone();
        bad[field] = wrong;
        assert!(guard.finish(bad).await.is_err(), "{field}");
        assert_eq!(last().await, marker);
        assert!(cp.begin_verify(start).await.is_err());
        assert!(
            !cp.ch_before_replay_done("copy-a", start, &replay::copy("copy-a"))
                .await
                .unwrap()
        );
    }
    for (step, marker) in [
        ("12", json!({})),
        ("13", json!({"phase":"after_replay"})),
        ("14", json!({"attempt":Uuid::new_v4()})),
    ] {
        assert!(cp.begin_mutation(step, marker).await.is_err());
    }
    // A loader run has no resume check. A successful load cannot be
    // substituted for a pending resume, even with an identical checkpoint.
    let mut loaded = before.clone();
    loaded["sub_steps"].as_array_mut().unwrap().remove(1);
    loaded["sub_steps"][1] =
        json!({"name":"load","status":"done","details":{"container":"test-restore"}});
    let mut prefix = replay::pending(&before);
    prefix["sub_steps"].as_array_mut().unwrap().pop();
    loaded["sub_steps"][3]["details"] = json!({"action":"written","epoch":1,"position":null,"certificate":"bootstrap","closed_h":null,"timestamp_state":"bottom"});
    cp.begin_mutation("12", prefix.clone())
        .await
        .unwrap()
        .finish(loaded.clone())
        .await
        .unwrap();
    loaded["sub_steps"][3]["details"] = json!({"action":"written","epoch":1,"position":{"txid":900,"seq":41},"certificate":"processed","closed_h":920,"timestamp_state":"restored_missing"});
    cp.begin_mutation("12", prefix)
        .await
        .unwrap()
        .finish(loaded.clone())
        .await
        .unwrap();
    let guard = cp
        .begin_mutation("12", replay::pending(&before))
        .await
        .unwrap();
    assert!(guard.finish(loaded).await.is_err());
    let guard = cp
        .begin_mutation("12", replay::pending(&before))
        .await
        .unwrap();
    guard.finish(before.clone()).await.unwrap();
    let after = replay::report("after_replay", "copy-a", start);
    for epoch in [0, 8_388_608] {
        let mut bad = replay::pending(&before);
        bad["sub_steps"][0]["details"]["journal_epoch"] = json!(epoch);
        assert!(cp.begin_mutation("12", bad).await.is_err());
    }
    let mut swapped = replay::pending(&after);
    swapped["sub_steps"][0]["details"]["manifest_sha256"] = json!("42".repeat(32));
    assert!(
        !cp.ch_before_replay_done("copy-a", start, &swapped["sub_steps"][0]["details"])
            .await
            .unwrap()
    );
    assert!(cp.begin_mutation("12", swapped).await.is_err());
    for variant in 0..8 {
        let mut bad = after.clone();
        let steps = bad["sub_steps"].as_array_mut().unwrap();
        match variant {
            0 => {
                steps.pop();
            }
            1 => steps.swap(5, 6),
            2 => steps[7]["details"]["days"] = json!(2),
            3 => steps.push(steps[8].clone()),
            4 => steps[3]["details"]["closed_before_cut"] = json!(2),
            5 => steps[2]["details"]["rounds"] = json!(0),
            6 => steps[2]["details"]["mutations"] = json!(1),
            _ => steps[8]["details"]["processed_until"] = json!(start + Duration::seconds(1)),
        }
        let guard = cp
            .begin_mutation("12", replay::pending(&after))
            .await
            .unwrap();
        assert!(guard.finish(bad).await.is_err());
        assert!(cp.begin_verify(start).await.is_err());
    }
    cp.begin_mutation("12", replay::pending(&after))
        .await
        .unwrap()
        .finish(after)
        .await
        .unwrap();
    let verify_retry = async |step: &'static str, target: Value, result: Value| {
        let guard = cp.begin_mutation(step, target.clone()).await.unwrap();
        let marker = last().await;
        let mut failure = target.clone();
        failure["complete"] = json!(false);
        failure["code"] = json!("offline");
        guard.finish(failure).await.unwrap();
        assert_eq!(last().await["attempt"], marker["attempt"]);
        assert!(cp.begin_verify(start).await.is_err());
        let retry = cp.begin_mutation(step, target).await.unwrap();
        let new = last().await;
        assert_ne!(marker["attempt"], new["attempt"]);
        retry.finish(result).await.unwrap();
        assert_eq!(last().await["attempt"], new["attempt"]);
    };
    let floors = json!({"projects":2,"updated":3,"staging_floor":"unknown"});
    for wrong in [
        json!({"complete":true}),
        json!({"complete":true,"done":{"projects":2}}),
        json!({"complete":true,"done":{"projects":2,"updated":5,"staging_floor":"unknown"}}),
        json!({"complete":true,"done":{"projects":2,"updated":-1,"staging_floor":"unknown"}}),
        json!({"complete":true,"done":{"projects":2,"updated":3,"staging_floor":"known"}}),
        json!({"complete":true,"done":floors,"code":"offline"}),
        json!({"complete":false,"done":floors,"code":"offline"}),
    ] {
        let guard = cp.begin_mutation("13", json!({})).await.unwrap();
        let marker = last().await;
        assert!(guard.finish(wrong.clone()).await.is_err(), "{wrong}");
        assert_eq!(last().await, marker);
        assert!(cp.begin_verify(start).await.is_err());
    }
    assert!(
        cp.begin_mutation("13", json!({"done":floors}))
            .await
            .is_err()
    );
    verify_retry("13", json!({}), json!({"complete":true,"done":floors})).await;
    let gap = json!({"from":"2026-12-11T00:00:00Z","to":"2026-12-11T03:00:00Z","reason":"journal_new_epoch"});
    let mut done = gap.clone();
    done["existing"] = json!(2);
    done["inserted"] = json!(0);
    done["unknown_environment"] = json!(0);
    let unchanged = last().await;
    assert!(cp.begin_mutation("14", json!({})).await.is_err());
    for (field, invalid) in [
        ("reason", json!("unknown")),
        ("from", gap["to"].clone()),
        ("to", json!("bad")),
        ("to", json!("2026-12-11T00:00:00.0000001Z")),
        ("phase", Value::Null),
    ] {
        let mut bad = gap.clone();
        bad[field] = invalid;
        assert!(cp.begin_mutation("14", bad).await.is_err(), "{field}");
    }
    assert_eq!(last().await, unchanged);
    for (field, wrong) in [
        ("reason", json!("restore_backup_older_than_replay")),
        ("from", json!("2026-12-11T01:00:00Z")),
        ("to", json!("2026-12-11T04:00:00Z")),
        ("inserted", json!(-1)),
    ] {
        let guard = cp.begin_mutation("14", gap.clone()).await.unwrap();
        let marker = last().await;
        let mut bad = done.clone();
        bad[field] = wrong;
        assert!(
            guard
                .finish(json!({"complete":true,"done":bad}))
                .await
                .is_err(),
            "{field}"
        );
        assert_eq!(last().await, marker);
        assert!(cp.begin_verify(start).await.is_err());
    }
    verify_retry("14", gap, json!({"complete":true,"done":done})).await;
    cp.begin_verify(start).await.unwrap();
    cp.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn restore_audit_checks_across_page_boundaries_and_reserves_the_result() {
    use serde_json::json;
    let database = Database::new().await;
    let cp = Failover::new(cp_failover_pool(&database.admin).await);
    let start = Utc::now() - Duration::minutes(1);
    cp.pause_for_restore("restore audit paging").await.unwrap();
    let count = async || {
        sqlx::query_scalar::<_,i64>("SELECT count(*) FROM operator_event WHERE action IN ('restore.run','failover.run','maintenance.pause','maintenance.resume','ledger.set_epoch') AND id >= (SELECT id FROM operator_event WHERE action='restore.run' AND details->>'step'='1' ORDER BY id DESC LIMIT 1)").fetch_one(&database.admin).await.unwrap()
    };
    let fill = async |n: i64| {
        let missing = n - count().await;
        assert!(missing > 0);
        sqlx::query("INSERT INTO operator_event(actor_kind,target_type,action,details) SELECT 'operator','system','restore.run',$1 FROM generate_series(1,$2::bigint)")
            .bind(json!({"step":"5","result":{}})).bind(missing).execute(&database.admin).await.unwrap();
        assert_eq!(count().await, n);
    };
    let mut report = json!({"started_at":start,"verified":false,"checks":[]});
    fill(256).await;
    let attempt = cp.begin_verify(start).await.unwrap();
    cp.record_verify(attempt, &mut report).await.unwrap();
    // The pending verification above is row 257, returned by both queries.
    // It must participate exactly once, including fields outside result.
    let overlap = cp.begin_verify(start).await.unwrap();
    let changed = sqlx::query("UPDATE operator_event SET details=details || '{\"extra\":true}'::jsonb WHERE id=(SELECT id FROM operator_event WHERE details->>'step'='15' ORDER BY id LIMIT 1)")
        .execute(&database.admin).await.unwrap();
    assert_eq!(changed.rows_affected(), 1);
    assert!(cp.record_verify(overlap, &mut report).await.is_err());
    fill(511).await;
    let target = json!({"from":"2026-12-11T00:00:00Z","to":"2026-12-11T03:00:00Z","reason":"journal_new_epoch"});
    let guard = cp.begin_mutation("14", target.clone()).await.unwrap();
    let mut done = target;
    done["existing"] = json!(0);
    done["inserted"] = json!(2);
    done["unknown_environment"] = json!(0);
    guard
        .finish(json!({"complete":true,"done":done}))
        .await
        .unwrap();
    let attempt = cp.begin_verify(start).await.unwrap();
    sqlx::query("UPDATE operator_event SET details=jsonb_set(details,'{result}', 'true') WHERE id=(SELECT id FROM operator_event WHERE details->>'step'='5' ORDER BY id DESC LIMIT 1)").execute(&database.admin).await.unwrap();
    assert!(cp.record_verify(attempt, &mut report).await.is_err());
    fill(4094).await;
    let attempt = cp.begin_verify(start).await.unwrap();
    cp.record_verify(attempt, &mut report).await.unwrap();
    assert_eq!(count().await, 4096);
    assert!(cp.begin_verify(start).await.is_err());
    assert_eq!(count().await, 4096);
    cp.close().await;
}

// A recorded replay interval is not a worker receipt. Even a report
// carrying every positive check cannot replace the missing observation.
// Each refusal is paired with the same sequence without the marker, so
// only the `replay_pending` row separates the two outcomes.
#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn restore_audit_pending_replay_keeps_reports_closed() {
    use metrilark_ops::restore::cp_failover::FailoverError;
    use metrilark_ops::restore::verify::{Check, Outcome, Report};
    use serde_json::json;
    const PENDING: FailoverError = FailoverError("ledger_hourly_evidence_unavailable");
    const CHAIN: FailoverError = FailoverError("restore_transition_unconfirmed");
    const UNBOUND: FailoverError = FailoverError("restore_incomplete");
    for pending in [false, true] {
        let database = Database::new().await;
        let cp = Failover::new(cp_failover_pool(&database.admin).await);
        let start = Utc::now() - Duration::minutes(1);
        cp.pause_for_restore("pending replay drill").await.unwrap();
        let insert = async |details: Value| {
            sqlx::query("INSERT INTO operator_event(actor_kind,target_type,action,details) VALUES ('operator','system','restore.run',$1)")
                .bind(details).execute(&database.admin).await.unwrap();
        };
        if pending {
            insert(json!({"step":"9","result":{"stage":{"kind":"replay_pending"}}})).await;
        }
        let positive = async || {
            let attempt = cp.begin_verify(start).await.unwrap();
            let mut report =
                Report::new(Check::ALL.map(|c| (c, Outcome::Passed(json!({})))).to_vec()).to_json();
            report["started_at"] = json!(start);
            (attempt, report)
        };
        // The stored pair `begin_verify` and `record_verify` write: a
        // reservation, then the report carrying its attempt id.
        let reserved = async |report: &mut Value| {
            let attempt = Uuid::new_v4();
            report["attempt"] = json!(attempt);
            insert(json!({"step":"15","result":{"started_at":start,"attempt":attempt,"verified":false,"pending":true}})).await;
            insert(json!({"step":"15","result":report.clone()})).await;
        };
        let (attempt, mut report) = positive().await;
        let recorded = cp.record_verify(attempt, &mut report).await;
        if !pending {
            // The control: an ordinary restore records and releases it.
            recorded.unwrap();
            cp.require_verified(start).await.unwrap();
            // A reserved copy of the stored report is released the same way,
            // so the refusal below is about the chain and not the pair.
            reserved(&mut report).await;
            cp.require_verified(start).await.unwrap();
            // An attempt id that no reservation issued is refused.
            report["attempt"] = json!(Uuid::new_v4());
            insert(json!({"step":"15","result":report.clone()})).await;
            assert_eq!(cp.require_verified(start).await, Err(UNBOUND));
            assert_eq!(cp.prepare_release(start).await.err(), Some(UNBOUND));
            // So is a second result for an attempt already consumed.
            reserved(&mut report).await;
            cp.require_verified(start).await.unwrap();
            insert(json!({"step":"15","result":report})).await;
            assert_eq!(cp.require_verified(start).await, Err(UNBOUND));
            cp.close().await;
            continue;
        }
        assert_eq!(recorded, Err(PENDING));
        // Differs from the refused report only by its overall verdict.
        let (attempt, mut partial) = positive().await;
        partial["verified"] = json!(false);
        assert_eq!(cp.record_verify(attempt, &mut partial).await, Err(PENDING));
        let mut diagnostic = json!({"started_at":start,"verified":false,"checks":[{"check":"ledger","outcome":"unavailable"}]});
        let attempt = cp.begin_verify(start).await.unwrap();
        cp.record_verify(attempt, &mut diagnostic).await.unwrap();
        assert_eq!(
            cp.prepare_release(start).await.err(),
            Some(FailoverError("restore_incomplete"))
        );

        // The same reserved report the control accepted. Only the
        // marker earlier in the chain refuses it now.
        reserved(&mut report).await;
        assert_eq!(cp.require_verified(start).await, Err(CHAIN));
        assert_eq!(cp.prepare_release(start).await.err(), Some(CHAIN));
        cp.close().await;
    }
}

// A single long run below the limit, then a late mutation outside the
// last accepted page. Never trim the prefix to make a run fit.
#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn restore_audit_large_history_keeps_the_first_and_last_pages() {
    use serde_json::json;
    let database = Database::new().await;
    let db = &database.admin;
    let cp = Failover::new(cp_failover_pool(db).await);
    let start = Utc::now() - Duration::minutes(1);
    cp.pause_for_restore("restore audit large pages")
        .await
        .unwrap();
    let count = async || {
        sqlx::query_scalar::<_,i64>("SELECT count(*) FROM operator_event WHERE id >= (SELECT id FROM operator_event WHERE action='restore.run' AND details->>'step'='1' ORDER BY id DESC LIMIT 1)").fetch_one(db).await.unwrap()
    };
    let initial = count().await;
    let row = json!({"step":"5","result":{"note":"a".repeat(8192)}});
    sqlx::query("INSERT INTO operator_event(actor_kind,target_type,action,details) SELECT 'operator','system','restore.run',$1 FROM generate_series(1,$2::bigint)").bind(row).bind(4094-initial).execute(db).await.unwrap();
    assert_eq!(count().await, 4094);
    let attempt = cp.begin_verify(start).await.unwrap();
    assert_eq!(count().await, 4095);
    // Keep the metadata, length and step unchanged. Only the earliest
    // payload changes after the verification marker was written.
    let changed=sqlx::query("UPDATE operator_event SET details=jsonb_set(details,'{result,note}',to_jsonb(repeat('b',8192))) WHERE id=(SELECT id FROM operator_event WHERE details->>'step'='5' ORDER BY id LIMIT 1)").execute(db).await.unwrap();
    assert_eq!(changed.rows_affected(), 1);
    let mut report = json!({"started_at":start,"verified":false,"checks":[]});
    assert!(cp.record_verify(attempt, &mut report).await.is_err());
    assert_eq!(count().await, 4095);
    sqlx::query("INSERT INTO operator_event(actor_kind,target_type,action,details) SELECT 'operator','system','restore.run',$1 FROM generate_series(1,2)").bind(json!({"step":"5","result":{}})).execute(db).await.unwrap();
    assert_eq!(count().await, 4097);
    assert!(cp.begin_verify(start).await.is_err());
    assert_eq!(count().await, 4097);
    cp.close().await;
}

// Many previous check lists and one large individual report. Verify a
// successful round trip before changing a nested check on an earlier page.
#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn restore_audit_large_verification_reports_preserve_prior_checks() {
    use serde_json::json;
    let database = Database::new().await;
    let db = &database.admin;
    let cp = Failover::new(cp_failover_pool(db).await);
    let start = Utc::now() - Duration::minutes(1);
    cp.pause_for_restore("restore verification pages")
        .await
        .unwrap();
    let inserted = sqlx::query(
        r#"
        WITH retries AS MATERIALIZED (
            SELECT i,uuidv7() AS attempt FROM generate_series(1,1024) i
        )
        INSERT INTO operator_event(actor_kind,target_type,action,details)
        SELECT 'operator','system','restore.run',jsonb_build_object(
            'step','15','result',jsonb_build_object('attempt',attempt,
              'started_at',$1::jsonb,'verified',false) ||
            CASE WHEN pending THEN jsonb_build_object('pending',true)
                 ELSE jsonb_build_object('checks',jsonb_build_array(jsonb_build_object(
                     'check','ledger','outcome','unavailable',
                     'message',repeat('x',CASE WHEN i=257 THEN 4194304 ELSE 32768 END)))) END)
        FROM retries CROSS JOIN (VALUES (true),(false)) AS kind(pending)
        ORDER BY i,pending DESC"#,
    )
    .bind(json!(start))
    .execute(db)
    .await
    .unwrap();
    assert_eq!(inserted.rows_affected(), 2048);
    let mut report = json!({"started_at":start,"verified":false,"checks":[]});
    let initial = cp.begin_verify(start).await.unwrap();
    cp.record_verify(initial, &mut report).await.unwrap();
    let retry = cp.begin_verify(start).await.unwrap();
    let changed=sqlx::query(r#"
        UPDATE operator_event SET details=jsonb_set(details,'{result,checks,0,message}',to_jsonb(repeat('y',4194304)))
        WHERE details->>'step'='15' AND length(details#>>'{result,checks,0,message}')=4194304"#)
        .execute(db).await.unwrap();
    assert_eq!(changed.rows_affected(), 1);
    assert!(cp.record_verify(retry, &mut report).await.is_err());
    let last: Value = sqlx::query_scalar(
        "SELECT details FROM operator_event WHERE action='restore.run' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(last["result"]["pending"], true);
    cp.close().await;
}

// The repeat of 5a must be atomic with its own step 15 reservation.
// An unrelated 5a is still a new operator action and supersedes it.
#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn restore_verify_export_repeat_is_atomic() {
    use metrilark_ops::restore::verify::{Check, Outcome, Report};
    use serde_json::json;
    let database = Database::new().await;
    let db = &database.admin;
    let project = project(db).await;
    let expired = ready_export(db, &project).await;
    let valid = ready_export(db, &project).await;
    sqlx::query("UPDATE public.export SET expires_at=now()-interval '1 minute' WHERE id=$1")
        .bind(expired)
        .execute(db)
        .await
        .unwrap();
    let masked = async |id: Uuid| {
        sqlx::query_scalar::<_, bool>("SELECT enc_identity IS NULL FROM public.export WHERE id=$1")
            .bind(id)
            .fetch_one(db)
            .await
            .unwrap()
    };
    let cp = Failover::new(cp_failover_pool(db).await);
    let since = Utc::now() - Duration::minutes(1);
    cp.pause_for_restore("restore verification").await.unwrap();
    sqlx::query("ALTER TABLE operator_event ADD CONSTRAINT fixture_refuse_pending CHECK (details->>'step' IS DISTINCT FROM '15') NOT VALID").execute(db).await.unwrap();
    assert!(cp.begin_verify_with_export_keys(since).await.is_err());
    assert!(!masked(expired).await && !masked(valid).await);
    sqlx::query("ALTER TABLE operator_event DROP CONSTRAINT fixture_refuse_pending")
        .execute(db)
        .await
        .unwrap();
    let (attempt, check) = cp.begin_verify_with_export_keys(since).await.unwrap();
    assert_eq!(check, Outcome::Passed(json!({"shredded":1,"remaining":0})));
    assert!(masked(expired).await && !masked(valid).await);
    let make_report = |check| {
        let mut report = Report::new(vec![(Check::ExportKeys, check)]).to_json();
        report["started_at"] = json!(since);
        report
    };
    let mut wrong = make_report(check);
    wrong["checks"][2]["details"]["shredded"] = json!(0);
    assert!(cp.record_verify(attempt, &mut wrong).await.is_err());
    let (attempt, check) = cp.begin_verify_with_export_keys(since).await.unwrap();
    assert_eq!(check, Outcome::Passed(json!({"shredded":0,"remaining":0})));
    let mut report = make_report(check);
    cp.record_verify(attempt, &mut report).await.unwrap();
    let (attempt, check) = cp.begin_verify_with_export_keys(since).await.unwrap();
    cp.shred_keys().await.unwrap();
    assert!(
        cp.record_verify(attempt, &mut make_report(check))
            .await
            .is_err()
    );
    assert!(cp.require_verified(since).await.is_err());
    cp.close().await;
}

//! 4-07 S11: `registry reconcile` under the `cp_failover` login against a live
//! migrated control plane (`scripts/ci.sh --only integration`), with the copy
//! in memory: ADR-0007 «Проверка» — a restore from before the fence gets it
//! back (keys revoked, reads closed, numbers above the copy), an unconfirmed
//! entry is held and the hold survives a rollback, a deferred reconcile ends
//! with `export_keys_shred`, and every run leaves a summary event.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;
mod seed;

use chrono::{Duration, Utc};
use fixture::Database;
use metrilark_ops::restore::cp_failover::Failover;
use metrilark_ops::restore::cp_failover::reconcile::{
    Mode, ReconcileError, ReconcileOptions, VoidKey,
};
use metrilark_storage::lifecycle_copy::{
    CopyError, CopyEvent, CopyHistory, FirstObject, HistoryFuture, HistoryPrefix, RegistryEntry,
};
use seed::{Project, count};
use uuid::Uuid;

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

    /// The project's fence as the runner wrote it: `scheduled` 9 days ago,
    /// the registry entry a day ago.
    fn fence(&mut self, project: &Project, job: Uuid, registry_seq: i64) -> RegistryEntry {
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
        entry
    }

    fn property_key(&mut self, project: &Project, registry_seq: i64) {
        let entry = RegistryEntry {
            registry_seq,
            id: Uuid::new_v4(),
            kind: "property_key".to_owned(),
            organization_id: Some(project.organization),
            project_id: Some(project.id),
            user_id: None,
            up_to_generation: None,
            key_name: Some("plan".to_owned()),
            fenced_at: Utc::now(),
        };
        self.add(entry.key(), entry.body(), 1);
    }
}

fn options(mode: Mode, deferred: bool) -> ReconcileOptions {
    ReconcileOptions {
        mode,
        confirm: false,
        deferred,
        journal_registry_seq: 0,
    }
}

async fn failover(database: &Database) -> Failover {
    Failover::new(seed::pool_as(&database.admin, "cp_failover").await)
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn reconcile_applies_copy_and_rebuilds_hold() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover = failover(&database).await;
    let project = seed::project(db).await;
    let mut copy = Copy::default();
    copy.fence(&project, Uuid::new_v4(), 40);
    copy.property_key(&project, 41);

    let refused = failover
        .reconcile(&copy, &VoidKey::compiled(), options(Mode::Promote, false))
        .await;
    assert_eq!(
        refused.err(),
        Some(ReconcileError("reconcile_requires_runner_pause"))
    );
    seed::pause(db).await;

    let first = failover
        .reconcile(&copy, &VoidKey::compiled(), options(Mode::Promote, false))
        .await
        .expect("reconcile");
    assert_eq!((first.restored, first.events_applied), (1, 1));
    assert_eq!(first.held, [(41, "property_key".to_owned())]);
    assert_eq!(first.lower_bound, 141);
    // Restored from before the fence: fenced, keys revoked, numbers above the copy.
    assert_eq!(project.state(db).await, "deleting.fenced");
    assert_eq!(project.live_keys(db).await, 0);
    assert!(seed::sequence(db, "deletion_registry_seq").await >= 140);
    assert!(seed::sequence(db, "lifecycle_seq").await >= 140);

    // A rollback of the hold table: the next run holds again; nothing re-applies.
    sqlx::query("DELETE FROM public.registry_hold")
        .execute(db)
        .await
        .expect("roll back");
    let again = failover
        .reconcile(&copy, &VoidKey::compiled(), options(Mode::Promote, false))
        .await
        .expect("repeat");
    assert_eq!((again.restored, again.present), (0, 1));
    assert_eq!(
        count(db, "SELECT count(*) FROM public.registry_hold WHERE registry_seq=41 AND confirmed_at IS NULL").await,
        1
    );
    // PITR with --confirm applies the held key; its hold is confirmed.
    let confirmed = ReconcileOptions {
        confirm: true,
        ..options(Mode::Pitr, false)
    };
    let last = failover
        .reconcile(&copy, &VoidKey::compiled(), confirmed)
        .await
        .expect("confirm");
    assert_eq!((last.restored, last.held.len()), (1, 0));
    assert_eq!(
        count(db, "SELECT count(*) FROM public.registry_hold WHERE registry_seq=41 AND confirmed_at IS NOT NULL").await,
        1
    );
    assert_eq!(
        count(db, "SELECT count(*) FROM public.operator_event WHERE action='registry.reconcile' AND target_type='system'").await,
        3
    );
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn deferred_reconcile_calls_export_keys_shred() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover = failover(&database).await;
    seed::pause(db).await;
    let empty = Copy::default();
    let summary = failover
        .reconcile(&empty, &VoidKey::compiled(), options(Mode::Promote, true))
        .await
        .expect("deferred reconcile");
    assert_eq!(summary.shredded, Some(0));
    let details: String = sqlx::query_scalar(
        "SELECT details::text FROM public.operator_event WHERE action='registry.reconcile' AND target_type='system'",
    )
    .fetch_one(db)
    .await
    .expect("summary event");
    assert!(details.contains(r#""deferred": true"#), "{details}");
    assert!(details.contains(r#""shredded": 0"#), "{details}");
    // The summary starts the orphan's 7 days even though nothing changed.
    let orphan = failover.orphan(Uuid::new_v4(), Uuid::new_v4()).await;
    assert_eq!(orphan.err(), Some(ReconcileError("orphan_not_due")));
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn failover_with_lost_fence_is_restored_by_reconcile() {
    // A promote that lost the fence's commit: the base still has the project
    // active and no registry row, so the worker would stop on a registry_seq
    // regression (journal cursor 40 > registry max). Reconcile puts the entry
    // back under its own number.
    let database = Database::new().await;
    let db = &database.admin;
    let failover = failover(&database).await;
    let project = seed::project(db).await;
    seed::pause(db).await;
    let mut copy = Copy::default();
    copy.fence(&project, Uuid::new_v4(), 40);
    let summary = failover
        .reconcile(
            &copy,
            &VoidKey::compiled(),
            ReconcileOptions {
                journal_registry_seq: 40,
                ..options(Mode::Promote, false)
            },
        )
        .await
        .expect("reconcile");
    assert_eq!(summary.restored, 1);
    assert_eq!(
        count(db, "SELECT max(registry_seq) FROM public.deletion_registry").await,
        40
    );
    assert_eq!(project.state(db).await, "deleting.fenced");
}

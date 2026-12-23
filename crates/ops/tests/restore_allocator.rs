//! 4-07 S13 `shared_core_allocator_acl_vectors` (card 4-07, «Receiving 0-37,
//! allocator core»): the shared allocator core as the actual `failover`
//! LOGIN on a migrated journal database prepared by
//! `scripts/ci/journal_allocator.py`. One node: the "standby" is the primary
//! itself, so replay is its own flush LSN; the two-node replay wait is the
//! production `restore::journal::Target`.

use metrilark_ops::restore::core::allocator::{
    AllocatorError, Candidate, ControlPlaneReadback, JournalPrimary, JournalTarget, Meta, Phase,
    Reserved, allocate, consume, register,
};
use metrilark_ops::restore::core::host_record::{RecordStore, Slot, State, parse_lsn};
use metrilark_ops::restore::journal::Primary;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, Row};
use uuid::Uuid;

const WIDTH: i64 = 1_099_511_627_776;

fn url(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is set by journal_allocator.py"))
}

async fn connect(name: &str) -> PgConnection {
    PgConnection::connect(&url(name))
        .await
        .unwrap_or_else(|error| panic!("{name}: {error}"))
}

/// The primary as its own standby.
struct SameNode(Primary);

impl JournalTarget for SameNode {
    async fn await_replay(&mut self, lsn: u64) -> Result<bool, AllocatorError> {
        let flushed = self.0.flush_lsn().await?;
        Ok(parse_lsn(&flushed).is_some_and(|flushed| flushed >= lsn))
    }

    async fn meta(&mut self) -> Result<Meta, AllocatorError> {
        self.0.meta().await
    }
}

struct ControlPlane(bool);

impl ControlPlaneReadback for ControlPlane {
    async fn verified(&mut self, _child: &Reserved) -> Result<bool, AllocatorError> {
        Ok(self.0)
    }
}

async fn json_row(admin: &mut PgConnection, sql: &str) -> Value {
    let row = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(admin)
        .await
        .expect(sql);
    row.try_get(0).expect("json")
}

/// Closed evidence v1 bound to the current meta/H, as the trusted actor would supply it (S14).
async fn evidence(admin: &mut PgConnection, operation: Uuid) -> Value {
    let meta = json_row(admin, "SELECT row_to_json(m) FROM journal.journal_meta m").await;
    let high = json_row(
        admin,
        "SELECT row_to_json(h) FROM journal.processing_highwater h",
    )
    .await;
    let text = |value: &Value| {
        if value.is_null() {
            Value::Null
        } else {
            Value::String(value.to_string().trim_matches('"').to_owned())
        }
    };
    json!({
        "version": 1, "dataset_id": meta["dataset_id"], "parent_activation_id": meta["activation_id"],
        "assignment_id": meta["assignment_id"], "operation_id": operation.to_string(),
        "target_slot": meta["designated_target"], "target_incarnation": meta["target_incarnation"],
        "receipt_id": Uuid::from_u128(0xc1).to_string(), "receipt_sha256": "cd".repeat(32),
        "system_identifier": "7300000000000000001", "parent_timeline": meta["generation"],
        "child_timeline": meta["generation"].as_i64().expect("generation") + 1, "fork_lsn": "0/3000060",
        "surviving_bottom": high["txid"].is_null(), "surviving_txid": text(&high["txid"]), "surviving_seq": high["seq"],
        "coverage_id": Uuid::from_u128(0xd1).to_string(), "coverage_sha256": "ef".repeat(32),
        "coverage_kind": "monotone_highwater_suffix", "closed_h": text(&high["closed_h"]),
        "certificate_kind": if high["closed_h"].is_null() { "bootstrap" } else { "monotone_processed" },
        "coverage_bytes": 0, "coverage_rows": 0,
    })
}

/// Statements `failover` must never get through, whatever the core does.
const DENIED: &[&str] = &[
    "SELECT pg_catalog.setval('journal.event_seq', 5)",
    "UPDATE journal.journal_meta SET generation = generation",
    "UPDATE journal.journal_meta SET phase = 'active'",
    "UPDATE journal.journal_meta SET assignment_id = NULL",
    "DELETE FROM journal.generation_lineage",
    "SELECT journal.install_generation_bounds(2)",
    "ALTER SEQUENCE journal.event_seq RESTART",
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the migrated journal database of scripts/ci/journal_allocator.py"]
async fn shared_core_allocator_acl_vectors() {
    let mut admin = connect("METRILARK_TEST_ALLOCATOR_ADMIN_URL").await;
    sqlx::query("SELECT journal.bootstrap_dataset()")
        .execute(&mut admin)
        .await
        .expect("bootstrap e1");
    let directory = std::env::temp_dir().join(format!("allocator-live-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir(&directory).expect("record dir");
    let store = RecordStore::new(&directory);
    let lock = store.lock().expect("lock");
    let candidate = Candidate {
        target: Slot::B,
        target_incarnation: Uuid::from_u128(0xb2),
        assignment: Uuid::from_u128(0xa2),
        expected_assignment: None,
        receipt_sha256: "cd".repeat(32),
    };

    // Foreign role: the helpers refuse worker_reader, and no marker precedes the refusal.
    {
        let mut foreign = Primary::new(connect("METRILARK_TEST_ALLOCATOR_FOREIGN_URL").await);
        let mut target = SameNode(Primary::new(
            connect("METRILARK_TEST_ALLOCATOR_FAILOVER_URL").await,
        ));
        let refused = register(&mut foreign, &mut target, &lock, &candidate).await;
        assert_eq!(refused, Err(AllocatorError::Journal("permission_denied")));
        assert_eq!(
            lock.read(),
            Ok(None),
            "a host record before the registration COMMIT"
        );
        foreign.into_inner().close().await.expect("close foreign");
    }

    let mut primary = Primary::new(connect("METRILARK_TEST_ALLOCATOR_FAILOVER_URL").await);
    let mut target = SameNode(Primary::new(
        connect("METRILARK_TEST_ALLOCATOR_FAILOVER_URL").await,
    ));
    // A blind replacement of a non-existent candidate: CAS refuses, still no record.
    let blind = Candidate {
        expected_assignment: Some(Uuid::from_u128(0xee)),
        ..candidate.clone()
    };
    assert_eq!(
        register(&mut primary, &mut target, &lock, &blind).await,
        Err(AllocatorError::Journal("cas_refused"))
    );
    assert_eq!(lock.read(), Ok(None));

    let eligible = register(&mut primary, &mut target, &lock, &candidate)
        .await
        .expect("register");
    assert_eq!(
        (eligible.state, eligible.generation, eligible.assignment),
        (State::Eligible, 1, Some(candidate.assignment))
    );
    assert_eq!(
        register(&mut primary, &mut target, &lock, &candidate).await,
        Ok(eligible.clone()),
        "exact retry"
    );
    assert_eq!(store.read(), Ok(Some(eligible)), "durable on disk");

    let mut raw = connect("METRILARK_TEST_ALLOCATOR_FAILOVER_URL").await;
    for sql in DENIED {
        let error = sqlx::query(sqlx::AssertSqlSafe(*sql))
            .execute(&mut raw)
            .await
            .expect_err(sql);
        let code = error
            .as_database_error()
            .and_then(|database| database.code())
            .map(|code| code.into_owned());
        assert!(matches!(code.as_deref(), Some("42501")), "{sql}: {error}");
    }
    let memberships: i64 = sqlx::query("SELECT count(*) FROM pg_catalog.pg_auth_members WHERE member = 'failover'::regrole OR roleid = 'failover'::regrole")
        .fetch_one(&mut raw).await.expect("memberships").get(0);
    assert_eq!(memberships, 0, "failover belongs to no role");
    raw.close().await.expect("close raw");

    let operation = Uuid::from_u128(0x0b);
    let consuming = consume(&mut primary, &lock, operation)
        .await
        .expect("consume");
    assert_eq!(
        (consuming.state, consuming.child_generation),
        (State::Consuming, Some(2))
    );
    let proof = evidence(&mut admin, operation).await;
    // The control plane has not read back yet: reserved and pending, not published.
    let pending = allocate(&mut primary, &mut ControlPlane(false), &lock, &proof).await;
    assert_eq!(
        pending,
        Err(AllocatorError::Refused("control_plane_readback_pending"))
    );
    let meta = primary.meta().await.expect("meta");
    assert_eq!(
        (meta.generation, meta.phase, meta.operation),
        (2, Phase::Pending, Some(operation))
    );
    assert_eq!(
        store.read().expect("read").map(|record| record.state),
        Some(State::Consuming)
    );
    // Resume: the same reservation, then publish, then the record.
    let active = allocate(&mut primary, &mut ControlPlane(true), &lock, &proof)
        .await
        .expect("allocate");
    assert_eq!(
        (active.state, active.generation, active.slot),
        (State::Active, 2, Slot::B)
    );
    assert_eq!(
        allocate(&mut primary, &mut ControlPlane(true), &lock, &proof).await,
        Ok(active.clone()),
        "exact retry"
    );
    let meta = primary.meta().await.expect("meta");
    assert_eq!(
        (
            meta.generation,
            meta.phase,
            meta.activation,
            meta.active_slot
        ),
        (2, Phase::Active, active.activation, Slot::B)
    );
    let bounds: (String, String, i64) = {
        let row = sqlx::query("SELECT seqmin::text, seqmax::text, (SELECT count(*) FROM journal.generation_lineage) FROM pg_catalog.pg_sequence WHERE seqrelid = 'journal.event_seq'::regclass")
            .fetch_one(&mut admin).await.expect("sequence");
        (row.get(0), row.get(1), row.get(2))
    };
    assert_eq!(
        bounds,
        ((WIDTH + 1).to_string(), (2 * WIDTH).to_string(), 1)
    );
    drop(lock);
    let _ = std::fs::remove_dir_all(&directory);
}

//! A real same-activation CP CAS on a disposable journal fixture. The
//! host record is a fixture. The WAL frontier comes from PostgreSQL.
use super::*;
use crate::execute;
use metrilark_metering::restore_position::{
    FrozenCutView, JournalPos, ProofCapture, RestoreOrigin, SuffixCoverage, VerifiedCut,
};
use metrilark_ops::restore::core::{
    adjudication::Position,
    cut_file::{self, Body, Header, Manifest, Partition},
};
use metrilark_ops::restore::{
    core::rebase::{LedgerRebase, rebase_ledger},
    cp_failover::ledger_gap::LiveStep,
};

use metrilark_ops::host::{Node, NodePaths, SlotOwners, cut_store};
use metrilark_ops::restore::core::host_record::{HostRecord, State};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

#[path = "archive_commit.rs"]
mod commit;
#[path = "archive_pair.rs"]
mod pair;
#[path = "archive_preflight.rs"]
pub(super) mod preflight;
#[path = "archive_transport.rs"]
mod transport;
pub(super) use commit::{held_cut, retry};
pub(super) use transport::choice_peer;

fn registered(h: &Header, name: &str) -> Node {
    let dir = env::current_dir().unwrap().join(format!("store-{name}"));
    create_node(dir, h.dataset, h.activation, h.volume, h.bootstrap_sha256)
}

fn create_node(
    dir: PathBuf,
    dataset: Uuid,
    activation: Uuid,
    volume: Uuid,
    bootstrap: [u8; 32],
) -> Node {
    let node = setup_node(dir, Slot::A);
    let record = HostRecord {
        slot: Slot::A,
        dataset,
        volume_incarnation: volume,
        state: State::Active,
        generation: 1,
        activation,
        child_generation: None,
        assignment: None,
        operation: None,
        receipt_sha256: metrilark_ingestion::journal_readback::hex(&bootstrap),
        registered_lsn: None,
    };
    node.store().lock().unwrap().replace(&record).unwrap();
    node
}

fn setup_node(dir: PathBuf, which: Slot) -> Node {
    let slot = dir.join("state").join(which.as_str());
    fs::create_dir_all(&slot).unwrap();
    fs::create_dir_all(dir.join("journal").join(which.as_str())).unwrap();
    for folder in [&slot, slot.parent().unwrap()] {
        fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let profiles = dir.join("profiles");
    fs::write(
        &profiles,
        match which {
            Slot::A => b"journal-a\n",
            Slot::B => b"journal-b\n",
        },
    )
    .unwrap();
    fs::set_permissions(&profiles, fs::Permissions::from_mode(0o600)).unwrap();
    load_node(dir)
}

pub(super) fn original_standby() -> Node {
    load_node(env::current_dir().unwrap().join("store-standby"))
}

fn load_node(dir: PathBuf) -> Node {
    let root = fs::metadata(&dir).unwrap().uid();
    Node::load(&NodePaths {
        profiles: dir.join("profiles"),
        journal_root: dir.join("journal"),
        state_root: dir.join("state"),
        root,
        slot_owners: SlotOwners {
            slot_a: root,
            slot_b: root,
        },
    })
    .unwrap()
}

fn store(h: &Header, manifest: Manifest, name: &str) -> Node {
    let node = registered(h, name);
    let stored = cut_store::publish(&node, h, manifest, fs::File::open(name).unwrap()).unwrap();
    assert_eq!(stored.manifest(), manifest);
    fs::remove_file(name).unwrap();
    node
}

async fn header(f: &live::Fixture, op: &Operation) -> Header {
    let oid: i64 = sqlx::query_scalar("SELECT 'journal.event_test'::regclass::oid::bigint")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let lower = crate::fixture_hour(12);
    Header {
        operation: op.operation_id,
        pause: id(88),
        coverage: id(0x7791),
        dataset: op.target.dataset_id,
        activation: op.target.activation_id,
        volume: id(77),
        bootstrap_sha256: [12; 32],
        source_sha256: [13; 32],
        registrations_sha256: [14; 32],
        system_identifier: 7300000000000000001,
        timeline: 1,
        flush_lsn: 0x3060,
        certified: Position {
            txid: 150,
            seq: 150,
        },
        closed_h: 155,
        partitions: vec![Partition {
            oid: oid.try_into().unwrap(),
            lower,
            upper: lower + Duration::hours(1),
        }],
    }
}

fn file(header: &Header, middle: u64, shift: i64, name: &str) -> Manifest {
    let target = fs::File::create_new(name).unwrap();
    let first = header.partitions[0].lower;
    let (saved, manifest) = Body::start(target, header)
        .unwrap()
        .append(
            Position {
                txid: middle,
                seq: middle as i64,
            },
            first,
        )
        .unwrap()
        .append(
            Position {
                txid: 202,
                seq: 202,
            },
            first + Duration::microseconds(shift),
        )
        .unwrap()
        .finish()
        .unwrap();
    saved.sync_all().unwrap();
    drop(saved);
    cut_file::verify(fs::File::open(name).unwrap(), header, manifest).unwrap();
    manifest
}

fn request(op: &Operation, middle: u64, saved: cut_store::Stored<'_>) -> LedgerRebase {
    let origin = RestoreOrigin {
        dataset_id: op.target.dataset_id,
        activation_id: op.target.activation_id,
    };
    let suffix = vec![
        JournalPos::new(middle, middle as i64),
        JournalPos::new(202, 202),
    ];
    let cut = FrozenCutView {
        parent: origin,
        child: origin,
        certified: JournalPos::new(150, 150),
        suffix,
    };
    LedgerRebase {
        operation_id: op.operation_id,
        cut: VerifiedCut::verify(
            cut,
            SuffixCoverage::Complete,
            ProofCapture::Complete {
                body_bytes: saved.manifest().bytes(),
                rows: 2,
            },
        )
        .unwrap(),
        ancestry: Some(saved.ledger_receipt(op.source.cp_cursor).unwrap()),
        target_epoch: 1,
    }
}

pub(super) async fn refuse_old_or_ambiguous(
    f: &live::Fixture,
    cp: &Failover,
    endpoint: Endpoint<'_>,
    op: &Operation,
    db: &PgPool,
    stale: bool,
) {
    let h = header(f, op).await;
    let m = file(&h, 201, 0, "proof");
    let node = store(&h, m, "proof");
    let req = request(op, 201, cut_store::reopen(&node, &h, m).unwrap());
    if !stale {
        cp.pause_for_restore("restore_test").await.unwrap();
    }
    rebase_ledger(cp, &req).await.unwrap();
    if stale {
        cp.pause_for_restore("restore_test").await.unwrap();
    } else {
        let mut other = req.clone();
        other.operation_id = Uuid::new_v4();
        rebase_ledger(cp, &other).await.unwrap();
    }
    let run = async || {
        let proof = cut_store::reopen(&node, &h, m).unwrap();
        cp.confirm_live_step(LiveStep::Source, &req, proof, &f.pool, endpoint, None)
            .await
    };
    assert!(
        cp.inspect_live_gap(op.operation_id, &f.pool, endpoint, None)
            .await
            .is_ok()
    );
    assert!(run().await.is_err());
    if stale {
        // A replacement audit event after the new pause must not make
        // an old immutable CAS look fresh.
        execute(
            db,
            "UPDATE public.operator_event SET id=uuidv7(),at=now() WHERE action='ledger.set_epoch'",
        )
        .await;
    } else {
        // Missing second event does not remove the second operation.
        sqlx::query(
            "DELETE FROM public.operator_event WHERE action='ledger.set_epoch' AND target_id<>$1",
        )
        .bind(op.operation_id)
        .execute(db)
        .await
        .unwrap();
    }
    assert!(run().await.is_err());
    assert_eq!(
        count(
            db,
            "SELECT count(*) FROM operator_event WHERE details->>'step' IN ('7','8','9')"
        )
        .await,
        0
    );
    assert!(!fs::exists("calls").unwrap());
}

pub(super) async fn refuse_changed_audit(db: &PgPool, cp: &Failover, id: Uuid) {
    let original = cp.gap_status(id).await.unwrap().stage;
    for (selector, key) in [
        ("7", "ancestry"),
        ("7", "coverage"),
        ("8", "source"),
        ("9", "origin"),
    ] {
        let (row,old):(Uuid,Value)=sqlx::query_as("SELECT id,details FROM public.operator_event WHERE action='restore.run' AND details->>'step'=$1 ORDER BY id LIMIT 1")
            .bind(selector).fetch_one(db).await.unwrap();
        let mut changed = old.clone();
        let target = if selector == "9" {
            &mut changed["result"]["stage"]
        } else {
            &mut changed["result"]
        };
        assert!(!target[key].is_null());
        target[key] = if selector == "8" {
            json!(Uuid::new_v4())
        } else {
            json!(vec![19u8; 32])
        };
        let replace = async |details: Value| {
            sqlx::query("UPDATE public.operator_event SET details=$1 WHERE id=$2")
                .bind(details)
                .bind(row)
                .execute(db)
                .await
                .unwrap();
        };
        replace(changed).await;
        assert!(cp.gap_status(id).await.is_err(), "changed step {selector}");
        replace(old).await;
        assert_eq!(cp.gap_status(id).await.unwrap().stage, original);
    }
    let duplicate:Uuid=sqlx::query_scalar("INSERT INTO public.operator_event (actor_kind,target_type,target_id,action,details) SELECT actor_kind,target_type,target_id,action,details FROM public.operator_event WHERE action='ledger.set_epoch' RETURNING id").fetch_one(db).await.unwrap();
    assert!(cp.gap_status(id).await.is_err());
    sqlx::query("DELETE FROM public.operator_event WHERE id=$1")
        .bind(duplicate)
        .execute(db)
        .await
        .unwrap();
    assert_eq!(cp.gap_status(id).await.unwrap().stage, original);
}

// The publishing process exits without transferring a header, digest,
// coverage ID, WAL address or any rows to the recovering process.
pub(super) async fn capture_process() {
    use crate::{PgConnectOptions, PgPoolOptions, variable};
    assert_eq!(env::var("METRILARK_TEST_STEP9_CASE").unwrap(), "pages");
    let database = variable("DATABASE").unwrap();
    assert!(database.starts_with("salt_rotator_billing_"));
    let op = Uuid::parse_str(&env::var("TEST_OP").unwrap()).unwrap();
    let opts = PgConnectOptions::new_without_pgpass()
        .host("127.0.0.1")
        .port(variable("PORT").unwrap().parse().unwrap())
        .database(&database)
        .username("cp_failover")
        .password(&variable("PASSWORD").unwrap());
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    let f = live::Fixture::connect(&pool).await.unwrap();
    let cp = Failover::new(pool.clone());
    let nodes = nodes();
    let node = load_node(env::current_dir().unwrap().join("store-pages"));
    let result =
        Box::pin(cp.capture_live_cut(op, &f.pool, Endpoint::Remote(&nodes, Slot::A), &node)).await;
    assert!(result.is_err());
    assert!(
        fs::exists(
            node.state_dir
                .join("first-cuts")
                .join(op.to_string())
                .join("body.ndjson")
        )
        .unwrap()
    );
    f.pool.close().await;
    pool.close().await;
}

pub(super) async fn check_physical(
    f: &live::Fixture,
    cp: &Failover,
    endpoint: Endpoint<'_>,
    op: &Operation,
    db: &PgPool,
) {
    let node = registered(&header(f, op).await, "physical");
    let id = op.operation_id;
    let reopen = async || cp.reopen_live_cut(id, &f.pool, endpoint, &node).await;
    assert!(
        Box::pin(cp.capture_live_cut(id, &f.pool, endpoint, &node))
            .await
            .is_err()
    );
    let original = fs::read_to_string("behind-slot_b").unwrap();
    assert!(!fs::exists("ready-slot_a").unwrap());
    let directory = node.state_dir.join("first-cuts").join(id.to_string());
    let inode = || fs::metadata(directory.join("body.ndjson")).unwrap().ino();
    let first = inode();
    assert!(Box::pin(reopen()).await.is_err());
    assert_eq!(
        count(db, "SELECT count(*) FROM ledger_rebase_operation").await,
        0
    );
    live::resume_replica();
    let cut = Box::pin(reopen()).await.unwrap();
    assert_eq!(cut.header.flush_lsn.to_string(), original);
    assert_eq!(cut.manifest.rows(), 2);
    for step in [
        LiveStep::BindLedger,
        LiveStep::Source,
        LiveStep::Unchanged,
        LiveStep::ReplayPending,
        LiveStep::ReplayPending,
    ] {
        for marker in ["ready-slot_b", "ready-slot_a"] {
            assert_eq!(fs::read_to_string(marker).unwrap(), original);
            fs::remove_file(marker).unwrap();
        }
        let proof = cut_store::reopen(&node, &cut.header, cut.manifest).unwrap();
        on_heap(|| cp.confirm_live_step(step, &cut.request, proof, &f.pool, endpoint, None))
            .await
            .unwrap();
    }
    assert_eq!(fs::read_to_string("ready-slot_b").unwrap(), original);
    assert_eq!(fs::read_to_string("ready-slot_a").unwrap(), original);
    assert_eq!(first, inode());
    assert_eq!(cp.gap_status(id).await.unwrap().stage, "replay_pending");
    assert_eq!(checkpoints(db).await, 1);
    assert_eq!(Box::pin(reopen()).await.unwrap().header, cut.header);
    assert_eq!(
        count(db, "SELECT count(*) FROM ledger_rebase_operation").await,
        1
    );
    assert_eq!(
        count(
            db,
            "SELECT count(*) FROM operator_event WHERE details->>'step' IN ('7','8')"
        )
        .await,
        2
    );
}

pub(super) async fn check_pages(
    f: &live::Fixture,
    cp: &Failover,
    endpoint: Endpoint<'_>,
    op: &Operation,
    db: &PgPool,
) {
    use sqlx::{Connection, PgConnection};
    let node = registered(&header(f, op).await, "pages");
    let capture = async || {
        cp.capture_live_cut(op.operation_id, &f.pool, endpoint, &node)
            .await
    };
    let opts = (*f.pool.connect_options())
        .clone()
        .username("journal_guard");
    let writer = PgConnection::connect_with(&opts).await.unwrap();
    assert!(Box::pin(capture()).await.is_err());
    assert!(!fs::exists("store-pages/state/slot_a/first-cut-pins").unwrap());
    writer.close().await.unwrap();
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .unwrap();
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .env_clear()
        .env("PATH", env::current_dir().unwrap())
        .env(MODE, "capture")
        .env("METRILARK__CONTROL_DB__DATABASE", database)
        .env(
            "METRILARK__CONTROL_DB__PORT",
            crate::variable("PORT").unwrap(),
        )
        .env(
            "METRILARK__CONTROL_DB__PASSWORD",
            crate::variable("PASSWORD").unwrap(),
        )
        .env("TEST_OP", op.operation_id.to_string())
        .args(["--ignored", "--exact", TEST, "--nocapture"]);
    live::forward(&mut child);
    fs::write("cut-fault", "lost-after-publish").unwrap();
    assert!(child.status().unwrap().success());
    assert!(fs::exists("seen-slot_b").unwrap());
    fs::remove_file("cut-fault").unwrap();
    let resume = async || {
        cp.reopen_live_cut(op.operation_id, &f.pool, endpoint, &node)
            .await
    };
    let cut = Box::pin(resume()).await.unwrap();
    assert_eq!(
        fs::read_to_string("seen-slot_b").unwrap(),
        cut.header.flush_lsn.to_string()
    );
    assert!(Box::pin(capture()).await.is_err());
    assert_eq!(Box::pin(resume()).await.unwrap().header, cut.header);
    assert_eq!(cut.manifest.rows(), 4100);
    let suffix = &cut.request.cut.cut().suffix;
    assert_eq!(suffix.len(), 4100);
    for (entry, n) in suffix.iter().zip(201..=4300) {
        assert_eq!(*entry, JournalPos::new(n, n as i64));
    }
    assert_eq!(
        count(db, "SELECT count(*) FROM ledger_rebase_operation").await,
        0
    );
}

pub(super) async fn confirm_replay(
    f: &live::Fixture,
    cp: &Failover,
    endpoint: Endpoint<'_>,
    op: &Operation,
    db: &PgPool,
) {
    let id = op.operation_id;
    let (node, h, _, _) = f.source.get().unwrap();
    let record = async || {
        let source = f.operation(id);
        cp.confirm_live_step(
            LiveStep::ReplayPending,
            source.request,
            source.stored,
            &f.pool,
            endpoint,
            None,
        )
        .await
    };
    fs::write("cut-fault", "behind").unwrap();
    assert!(Box::pin(record()).await.is_err());
    live::observed_fault(h, "behind");
    assert_eq!(checkpoints(db).await, 0);
    Box::pin(record()).await.unwrap();
    let restored = Box::pin(cp.reopen_live_cut(id, &f.pool, endpoint, node))
        .await
        .unwrap();
    assert_eq!(&restored.header, h);
    let proof = cut_store::reopen(node, h, restored.manifest).unwrap();
    on_heap(|| {
        cp.confirm_live_step(
            LiveStep::ReplayPending,
            &restored.request,
            proof,
            &f.pool,
            endpoint,
            None,
        )
    })
    .await
    .unwrap();
    let status = cp.gap_status(id).await.unwrap();
    assert_eq!(status.stage, "replay_pending");
    assert!(!status.archive_planned);
    assert_eq!(
        (status.adjustments, status.inserted, status.skipped),
        (None, None, None)
    );
    assert_eq!(checkpoints(db).await, 1);
    let (event, details): (Uuid, Value) = sqlx::query_as(
        "SELECT id,details FROM operator_event WHERE action='restore.run' AND details->>'step'='9'",
    )
    .fetch_one(db)
    .await
    .unwrap();
    let stage = &details["result"]["stage"];
    assert_eq!(stage["from"], json!(op.source.cp_cursor));
    assert_eq!(stage["through"], json!(op.source.frozen_cut));
    let set = async |d: Value| {
        sqlx::query("UPDATE operator_event SET details=$1 WHERE id=$2")
            .bind(d)
            .bind(event)
            .execute(db)
            .await
            .unwrap();
    };
    for (field, value) in [
        ("origin", json!(vec![1u8; 32])),
        ("through", json!(op.source.cp_cursor)),
        ("from", json!(op.source.frozen_cut)),
    ] {
        let mut bad = details.clone();
        bad["result"]["stage"][field] = value;
        assert_ne!(bad, details);
        set(bad).await;
        assert!(cp.gap_status(id).await.is_err());
        assert!(Box::pin(record()).await.is_err());
        set(details.clone()).await;
    }
    assert_eq!(cp.gap_status(id).await.unwrap().stage, "replay_pending");
    assert_eq!(checkpoints(db).await, 1);
    assert!(!fs::exists("calls").unwrap());
    no_corrections(db).await;
}

pub(super) async fn confirm(
    f: &live::Fixture,
    cp: &Failover,
    endpoint: Endpoint<'_>,
    op: &Operation,
    db: &PgPool,
    restore: &PgPool,
) {
    let reference = header(f, op).await;
    let node = if f.ledger.get().is_some() {
        original_node()
    } else if has_selection() {
        let node = original_node();
        let request = metrilark_metering::HourlyEvidenceRequest {
            operation_id: op.operation_id,
            dataset_id: op.target.dataset_id,
            activation_id: op.target.activation_id,
            epoch: op.target.epoch,
            organization_scope: metrilark_metering::OrganizationScope::All,
            from_hour: op.scope.from_hour,
            to_hour: op.scope.to_hour,
        };
        let day = selected_day();
        let archive = crate::archive_http::Archive::bound(day, &request);
        let reopen = async || {
            Box::pin(crate::archive_http::reopen(
                &node,
                &request,
                &[day],
                &archive.store,
            ))
            .await
        };
        for fault in [
            crate::archive_http::Fault::Missing,
            crate::archive_http::Fault::Changed,
        ] {
            archive.change(fault);
            assert!(Box::pin(reopen()).await.is_err());
        }
        archive.change(crate::archive_http::Fault::None);
        f.ledger.set(Box::pin(reopen()).await.unwrap()).unwrap();
        node
    } else {
        registered(&reference, "initial")
    };
    let captured = Box::pin(cp.capture_live_cut(op.operation_id, &f.pool, endpoint, &node))
        .await
        .unwrap();
    let reopen = async || {
        cp.reopen_live_cut(op.operation_id, &f.pool, endpoint, &node)
            .await
    };
    let recovered = Box::pin(reopen()).await.unwrap();
    assert_eq!(recovered.header, captured.header);
    assert_eq!(recovered.manifest, captured.manifest);
    assert_eq!(recovered.request.ancestry, captured.request.ancestry);
    drop(captured);
    let (h, m, req) = (recovered.header, recovered.manifest, recovered.request);
    assert_eq!(h.partitions, reference.partitions);
    assert_eq!(h.certified, reference.certified);
    assert_eq!(h.closed_h, reference.closed_h);
    assert_eq!(m.rows(), 2);
    let (system,timeline,flush):(i64,i64,String)=sqlx::query_as("SELECT system_identifier,timeline_id::bigint,pg_current_wal_flush_lsn()::text FROM pg_control_system(),pg_control_checkpoint()")
        .fetch_one(&f.pool).await.unwrap();
    assert_eq!(h.system_identifier, system as u64);
    assert_eq!(i64::from(h.timeline), timeline);
    assert!(h.flush_lsn <= metrilark_ops::restore::core::host_record::parse_lsn(&flush).unwrap());
    assert_eq!(
        req.cut.cut().suffix,
        [JournalPos::new(201, 201), JournalPos::new(202, 202)]
    );
    f.source
        .set((node.clone(), h.clone(), m, req.clone()))
        .unwrap();
    let plan = f.plan.as_ref();
    let step = async |kind, r: &LedgerRebase| {
        let proof = f.attach(cut_store::reopen(&node, &h, m).unwrap());
        on_heap(|| cp.confirm_live_step(kind, r, proof, &f.pool, endpoint, plan)).await
    };
    let recover = async || {
        Box::pin(cp.recover_live_gap_on(
            f.operation(op.operation_id),
            &f.pool,
            endpoint,
            plan,
            &mut CpArchiveLoader::new(restore.clone()),
            &mut CpGapWriter::new(restore.clone()),
        ))
        .await
    };
    let paired = env::var(live::CASE).as_deref() == Ok("selected");
    let boundary = async |kind| {
        if paired {
            Box::pin(commit::boundaries(db, &node, kind, async || {
                on_heap(|| step(kind, &req)).await.is_ok()
            }))
            .await;
        }
    };
    // Disappear after the object checks. A previously acquired Retained
    // and both successful quiet probes are insufficient for a write.
    let lose_peer = async |kind| {
        if paired {
            fs::rename("store-standby", "offline-peer").unwrap();
            assert!(on_heap(|| step(kind, &req)).await.is_err());
            fs::rename("offline-peer", "store-standby").unwrap();
        }
    };
    if paired {
        // Simulate the simultaneous loss of both primary choice files
        // before capture. An otherwise authentic cut and a matching new
        // ancestry receipt must not admit an unselected archive.
        let empty = registered(&h, "empty-choice");
        let body = node
            .state_dir
            .join("first-cuts")
            .join(h.operation.to_string())
            .join("body.ndjson");
        let other = cut_store::publish(&empty, &h, m, fs::File::open(body).unwrap()).unwrap();
        let mut unbound = req.clone();
        unbound.ancestry = Some(other.ledger_receipt(op.source.cp_cursor).unwrap());
        assert_ne!(unbound.ancestry, req.ancestry);
        assert!(
            on_heap(|| cp.confirm_live_step(
                LiveStep::BindLedger,
                &unbound,
                other,
                &f.pool,
                endpoint,
                plan
            ))
            .await
            .is_err(),
            "unselected archive admitted"
        );
    }
    Box::pin(lose_peer(LiveStep::BindLedger)).await;
    assert!(on_heap(|| step(LiveStep::Source, &req)).await.is_err());
    assert_eq!(
        count(db, "SELECT count(*) FROM ledger_rebase_operation").await,
        0
    );
    if plan.is_none() {
        // Even a well-formed file with its own matching receipt cannot
        // authorize a first CAS for a different retained timestamp or OID.
        for name in [
            "pre-time",
            "pre-oid",
            "pre-system",
            "pre-timeline",
            "pre-source",
            "pre-wal",
            "pre-pause",
        ] {
            let mut other = h.clone();
            match name {
                "pre-oid" => other.partitions[0].oid += 1,
                "pre-system" => other.system_identifier += 1,
                "pre-timeline" => other.timeline += 1,
                "pre-source" => other.source_sha256[3] ^= 1,
                "pre-wal" => other.flush_lsn = u64::MAX,
                "pre-pause" => other.pause = Uuid::new_v4(),
                _ => {}
            }
            let manifest = file(&other, 201, i64::from(name == "pre-time"), name);
            let alternate = store(&other, manifest, name);
            let reopen = || cut_store::reopen(&alternate, &other, manifest).unwrap();
            let changed = request(op, 201, reopen());
            assert!(
                on_heap(|| cp.confirm_live_step(
                    LiveStep::BindLedger,
                    &changed,
                    reopen(),
                    &f.pool,
                    endpoint,
                    plan
                ))
                .await
                .is_err()
            );
        }
        let mut bad = req.clone();
        bad.ancestry.as_mut().unwrap().sha256[0] ^= 1;
        assert!(on_heap(|| step(LiveStep::BindLedger, &bad)).await.is_err());
        assert_eq!(
            count(db, "SELECT count(*) FROM ledger_rebase_operation").await,
            0
        );
    }
    let inject = env::var("METRILARK_TEST_STEP9_CASE").unwrap() == "no-archive";
    if inject {
        for fault in ["behind", "not-flushed", "replaced-a", "replaced-b"] {
            fs::write("cut-fault", fault).unwrap();
            assert!(
                on_heap(|| step(LiveStep::BindLedger, &req)).await.is_err(),
                "{fault}"
            );
            live::observed_fault(&h, fault);
            assert_eq!(
                count(db, "SELECT count(*) FROM ledger_rebase_operation").await,
                0
            );
        }
    }
    if f.ledger.get().is_some() {
        if let Some(plan) = plan {
            // The archive hash stays unchanged. Even a consistent change
            // to both units and totals must be rejected before the CAS.
            let mut changed = plan.clone();
            changed.days.last_mut().unwrap().usage[0]["units"] = json!(11);
            *changed.totals.get_mut(&id(7)).unwrap() += 6;
            for wrong in [None, Some(&changed)] {
                let stored = f.operation(op.operation_id).stored;
                assert!(
                    on_heap(|| cp.confirm_live_step(
                        LiveStep::BindLedger,
                        &req,
                        stored,
                        &f.pool,
                        endpoint,
                        wrong
                    ))
                    .await
                    .is_err()
                );
            }
        }
        let bare = cut_store::reopen(&node, &h, m).unwrap();
        assert!(
            on_heap(|| cp.confirm_live_step(
                LiveStep::BindLedger,
                &req,
                bare,
                &f.pool,
                endpoint,
                plan
            ))
            .await
            .is_err()
        );
        let file = PathBuf::from("store-initial/state/slot_a/ledger-choices")
            .join(op.operation_id.to_string());
        let pin = PathBuf::from("store-initial/state/slot_a/ledger-choice-pins")
            .join(op.operation_id.to_string());
        for path in [&file, &pin] {
            let stale = f.operation(op.operation_id);
            fs::rename(path, "offline-choice").unwrap();
            assert!(cut_store::reopen(&node, &h, m).is_err());
            assert!(
                on_heap(|| cp.confirm_live_step(
                    LiveStep::BindLedger,
                    &req,
                    stale.stored,
                    &f.pool,
                    endpoint,
                    plan
                ))
                .await
                .is_err()
            );
            fs::rename("offline-choice", path).unwrap();
        }
        assert_eq!(
            count(db, "SELECT count(*) FROM ledger_rebase_operation").await,
            0
        );
    }
    Box::pin(boundary(LiveStep::BindLedger)).await;
    on_heap(|| step(LiveStep::BindLedger, &req)).await.unwrap();
    assert_eq!(
        Box::pin(reopen()).await.unwrap().request.ancestry,
        req.ancestry
    );
    assert!(
        Box::pin(cp.capture_live_cut(op.operation_id, &f.pool, endpoint, &node))
            .await
            .is_err()
    );
    on_heap(|| step(LiveStep::BindLedger, &req)).await.unwrap();
    assert_eq!(
        count(db, "SELECT count(*) FROM ledger_rebase_operation").await,
        1
    );
    let worker = metrilark_ops::restore::journal::rollback::CursorLead::take(&f.pool)
        .await
        .unwrap();
    assert!(on_heap(|| step(LiveStep::Source, &req)).await.is_err());
    worker.release().await;
    assert!(on_heap(|| step(LiveStep::Unchanged, &req)).await.is_err());
    assert!(Box::pin(recover()).await.is_err());
    if plan.is_none() {
        let mut bad = req.clone();
        bad.ancestry.as_mut().unwrap().sha256[0] ^= 1;
        assert!(on_heap(|| step(LiveStep::Source, &bad)).await.is_err());
        let mut changed = request(op, 200, cut_store::reopen(&node, &h, m).unwrap());
        changed.ancestry = req.ancestry;
        assert!(on_heap(|| step(LiveStep::Source, &changed)).await.is_err());
        // A readback taken before a complete disappearance must not
        // advance step 7, even if the request and CAS still match.
        let stale = cut_store::reopen(&node, &h, m).unwrap();
        let original = node
            .state_dir
            .join("first-cuts")
            .join(h.operation.to_string());
        let lost = node.state_dir.join("isolated");
        fs::rename(&original, &lost).unwrap();
        assert!(
            on_heap(|| cp.confirm_live_step(
                LiveStep::Source,
                &req,
                stale,
                &f.pool,
                endpoint,
                plan
            ))
            .await
            .is_err()
        );
        fs::rename(&lost, &original).unwrap();
        for name in [
            "time",
            "partition",
            "operation",
            "volume",
            "horizon",
            "flush",
            "timeline",
            "system",
        ] {
            let mut other = h.clone();
            match name {
                "partition" => other.partitions[0].oid += 1,
                "operation" => other.operation = Uuid::new_v4(),
                "volume" => other.volume = Uuid::new_v4(),
                "horizon" => other.closed_h += 1,
                "flush" => other.flush_lsn += 1,
                "timeline" => other.timeline += 1,
                "system" => other.system_identifier += 1,
                _ => {}
            }
            let wrong = file(&other, 201, i64::from(name == "time"), name);
            let alternate = store(&other, wrong, name);
            let proof = cut_store::reopen(&alternate, &other, wrong).unwrap();
            assert!(
                on_heap(|| cp.confirm_live_step(
                    LiveStep::Source,
                    &req,
                    proof,
                    &f.pool,
                    endpoint,
                    plan
                ))
                .await
                .is_err(),
                "{name}"
            );
        }
        bad.ancestry = None;
        assert!(on_heap(|| step(LiveStep::Source, &bad)).await.is_err());
        assert_eq!(
            count(
                db,
                "SELECT count(*) FROM operator_event WHERE details->>'step' IN ('7','8')"
            )
            .await,
            0
        );
    }
    if inject {
        fs::write("cut-fault", "replaced-b").unwrap();
        assert!(on_heap(|| step(LiveStep::Source, &req)).await.is_err());
        live::observed_fault(&h, "replaced-b");
        assert_eq!(
            count(
                db,
                "SELECT count(*) FROM operator_event WHERE details->>'step' IN ('7','8')"
            )
            .await,
            0
        );
    }
    Box::pin(lose_peer(LiveStep::Source)).await;
    Box::pin(boundary(LiveStep::Source)).await;
    on_heap(|| step(LiveStep::Source, &req)).await.unwrap();
    assert_eq!(Box::pin(reopen()).await.unwrap().manifest, m);
    assert!(
        on_heap(|| step(LiveStep::ReplayPending, &req))
            .await
            .is_err()
    );
    on_heap(|| step(LiveStep::Source, &req)).await.unwrap();
    assert!(on_heap(|| step(LiveStep::BindLedger, &req)).await.is_err());
    assert!(Box::pin(recover()).await.is_err());
    // Identical rows and CP CAS do not authorize a new physical snapshot.
    let mut newer = h.clone();
    newer.flush_lsn += 1;
    let after = file(&newer, 201, 0, "newer");
    let alternate = store(&newer, after, "newer");
    let proof = cut_store::reopen(&alternate, &newer, after).unwrap();
    assert!(
        on_heap(|| cp.confirm_live_step(LiveStep::Unchanged, &req, proof, &f.pool, endpoint, plan))
            .await
            .is_err()
    );
    if inject {
        fs::write("cut-fault", "behind").unwrap();
        assert!(on_heap(|| step(LiveStep::Unchanged, &req)).await.is_err());
        live::observed_fault(&h, "behind");
        assert_eq!(
            count(
                db,
                "SELECT count(*) FROM operator_event WHERE details->>'step' IN ('7','8')"
            )
            .await,
            1
        );
    }
    Box::pin(lose_peer(LiveStep::Unchanged)).await;
    Box::pin(boundary(LiveStep::Unchanged)).await;
    on_heap(|| step(LiveStep::Unchanged, &req)).await.unwrap();
    assert_eq!(Box::pin(reopen()).await.unwrap().header, h);
    if paired {
        fs::rename("store-standby", "offline-peer").unwrap();
        assert!(Box::pin(recover()).await.is_err());
        fs::rename("offline-peer", "store-standby").unwrap();
        assert_eq!(count(db, "SELECT count(*) FROM usage_ledger").await, 1);
        assert_eq!(checkpoints(db).await, 0);
    }
    if !f.expects_replay() {
        assert!(
            on_heap(|| step(LiveStep::ReplayPending, &req))
                .await
                .is_err()
        );
    }
    if inject {
        fs::write("cut-fault", "replaced-a").unwrap();
        assert!(Box::pin(recover()).await.is_err());
        live::observed_fault(&h, "replaced-a");
        assert!(!fs::exists("calls").unwrap());
    }
    on_heap(|| step(LiveStep::Unchanged, &req)).await.unwrap();
    let worker = metrilark_ops::restore::journal::rollback::CursorLead::take(&f.pool)
        .await
        .unwrap();
    assert!(Box::pin(recover()).await.is_err());
    worker.release().await;
    assert_eq!(
        count(
            db,
            "SELECT count(*) FROM operator_event WHERE details->>'step' IN ('7','8')"
        )
        .await,
        2
    );
    assert_eq!(
        count(
            db,
            "SELECT count(*) FROM operator_event WHERE action='ledger.set_epoch'"
        )
        .await,
        1
    );
    assert_eq!(
        count(db, "SELECT count(*) FROM ledger_rebase_operation").await,
        1
    );
    assert!(!fs::exists("calls").unwrap());
    assert_eq!(checkpoints(db).await, 0);
    no_corrections(db).await;
}

pub(super) fn original_node() -> Node {
    load_node(env::current_dir().unwrap().join("store-initial"))
}

// The parent owns the initial database. It is torn down before the operator
// starts with a new CP database, and no catalog or selected id is forwarded.
pub(super) async fn before_replacement(
    root: &std::path::Path,
) -> Option<crate::archive_bucket::Bucket> {
    use cut_store::selection::retain;
    let old = Database::new().await;
    let request = populated_hours(&old.admin).await;
    crate::archive_pitr::mark(&old.admin, root).await;
    let name: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(&old.admin)
        .await
        .unwrap();
    assert!(name.starts_with("salt_rotator_billing_"));
    fs::write(root.join("original-database"), name).unwrap();
    let node = create_node(
        root.join("store-initial"),
        request.dataset_id,
        request.activation_id,
        id(77),
        [12; 32],
    );
    let operation = id(76);
    let day = selected_day();
    let (bucket, selected) = if env::var(live::CASE).as_deref() == Ok("selected") {
        let (bucket, selected) = Box::pin(crate::archive_run::check(&old.admin, day)).await;
        (Some(bucket), selected)
    } else {
        (None, crate::archive_http::selected(&request, &[day]).await)
    };
    let other = crate::archive_http::selected(&request, &[day.pred_opt().unwrap(), day]).await;
    if bucket.is_some() {
        Box::pin(pair::save(root, node, operation, selected, other)).await;
    } else {
        retain(&node, operation, &selected).unwrap();
        assert!(retain(&node, operation, &other).is_err());
        retain(&node, operation, &selected).unwrap();
    }
    old.admin.close().await;
    drop(old);
    bucket
}

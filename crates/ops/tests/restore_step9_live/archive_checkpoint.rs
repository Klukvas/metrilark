//! Step 12 resume against the disposable ClickHouse and original journal.
//! The ordered path reserves a single successful rollback and replay.
use super::*;
use crate::archive_bucket::Bucket;
use metrilark_ops::restore::clickhouse::load::CopyDetails;
use metrilark_ops::restore::journal::rollback::CursorLead;

const JOURNAL: &str = "/run/secrets/restore-journal";
const MAINT: &str = "/run/secrets/restore-maint";
const ACCESS: &str = "/run/secrets/restore-access";
const KEY: &str = "/run/secrets/restore-key";
const BUILDER: &str = "/run/secrets/restore-builder";
const COLLECTOR: &str = "/run/secrets/restore-collector";
const READER: &str = "/run/secrets/restore-reader";
const UNUSED: &str = "/run/secrets/restore-unused";
const COPY: &str = "checkpoint-test";

pub(super) fn manifest() -> Value {
    let day = fixture_day();
    json!({"store":"ch","backup_id":COPY,"objects":copies::entries("ch"),"details":{
        "freeze_at":format!("{day}T12:31:00Z"),
        "clickhouse_migration_version":5,"mapping_v":1,"metrics_v":1,
        "schema_fingerprint":"ab".repeat(32),
        "ingest_checkpoint":{
            "dataset_id":id(81),"activation_id":id(82),"journal_epoch":1,
            "journal_txid":202,"journal_seq":202,
            "processed_until":format!("{day} 12:00:00.123456")
        }
    }})
}

async fn command(
    name: &str,
    since: DateTime<Utc>,
    port: u16,
    phase: &str,
    stream: &str,
    error: Option<&str>,
) -> Value {
    let db = env::var("METRILARK_TEST_STEP9_DATABASE").unwrap();
    assert!(db.starts_with("step9_"));
    assert_eq!(env::var("METRILARK_TEST_STEP9_PORT").unwrap(), "5444");
    let mut child = Operator::new("/usr/local/bin/metrilark");
    child
        .uid(UID)
        .gid(UID)
        .current_dir("/")
        .kill_on_drop(true)
        .env_clear()
        .args([
            "restore",
            "run",
            "--step",
            "12",
            "--phase",
            phase,
            "--ch",
            COPY,
            "--started-at",
            &since.to_rfc3339(),
        ])
        .env("METRILARK__ENV", "test")
        .env("METRILARK__PROCESSING__STREAM", stream)
        .env("METRILARK__CLICKHOUSE__URL", "http://127.0.0.1:8123")
        .env("METRILARK__CLICKHOUSE__DATABASE", database())
        .env("METRILARK__CLICKHOUSE__USER", "floor_check")
        .env("METRILARK__CLICKHOUSE__PASSWORD_FILE", CH)
        .env("METRILARK__CLICKHOUSE_MAINT__DATABASE", database())
        .env("METRILARK__CLICKHOUSE_MAINT__PASSWORD_FILE", MAINT)
        .env("METRILARK__JOURNAL_FAILOVER_DB__PORT", "5444");
    for (section, database, path) in [
        ("FAILOVER_DB", name, AUDIT),
        ("RESTORE_DB", name, CP),
        ("JOURNAL_FAILOVER_DB", db.as_str(), JOURNAL),
    ] {
        let prefix = format!("METRILARK__{section}__");
        child
            .env(format!("{prefix}DATABASE"), database)
            .env(format!("{prefix}PASSWORD_FILE"), path);
    }
    if phase == "after-replay" {
        // Only the ordered path receives rebuild credentials.
        let (builder, reader, collector) = if ordered_path() {
            (BUILDER, READER, COLLECTOR)
        } else {
            (UNUSED, UNUSED, UNUSED)
        };
        child
            .env(
                "METRILARK__CLICKHOUSE_BUILDER__URL",
                "http://127.0.0.1:8123",
            )
            .env("METRILARK__CLICKHOUSE_BUILDER__DATABASE", database())
            .env("METRILARK__CLICKHOUSE_BUILDER__PASSWORD_FILE", builder)
            .env("METRILARK__JOURNAL_WORKER_DB__DATABASE", &db)
            .env("METRILARK__JOURNAL_WORKER_DB__PORT", "5444")
            .env("METRILARK__JOURNAL_WORKER_DB__PASSWORD_FILE", reader)
            .env("METRILARK__COLLECTOR_DB__DATABASE", name)
            .env("METRILARK__COLLECTOR_DB__PASSWORD_FILE", collector);
    }
    for section in ["EVIDENCE", "SOURCE"] {
        let prefix = format!("METRILARK__BACKUP_{section}__");
        child
            .env(
                format!("{prefix}ENDPOINT"),
                format!("http://127.0.0.1:{port}"),
            )
            .env(format!("{prefix}BUCKET"), "restore")
            .env(format!("{prefix}REGION"), "us-east-1")
            .env(format!("{prefix}ACCESS_KEY_ID__FILE"), ACCESS)
            .env(format!("{prefix}SECRET_ACCESS_KEY__FILE"), KEY);
    }
    let output = timeout(Duration::from_secs(12), child.output())
        .await
        .unwrap()
        .unwrap();
    let out = String::from_utf8_lossy(&output.stdout);
    let err = String::from_utf8_lossy(&output.stderr);
    for path in [CH, CP, AUDIT, JOURNAL, MAINT, ACCESS, KEY, UNUSED] {
        let value = fs::read_to_string(path).unwrap();
        assert!(!out.contains(&value) && !err.contains(&value));
    }
    if ordered_path() {
        for path in [BUILDER, READER, COLLECTOR] {
            let value = fs::read_to_string(path).unwrap();
            assert!(!out.contains(&value) && !err.contains(&value));
        }
    }
    let codes: Vec<_> = err
        .lines()
        .filter(|line| {
            line.len() < 100 && line.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        })
        .collect();
    assert_eq!(codes, error.as_slice(), "{stream}");
    assert_eq!(output.status.success(), error.is_none());
    let reports: Vec<Value> = out
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|row| row["backup_id"] == COPY)
        .collect();
    let [report]: [Value; 1] = reports.try_into().unwrap();
    assert_eq!(report["code"], json!(error));
    assert_eq!(report["complete"], error.is_none());
    report
}

pub(in super::super) async fn exercise(
    admin: &PgPool,
    cp: &Failover,
    since: DateTime<Utc>,
    name: &str,
    ordered: bool,
) {
    install(JOURNAL, &env::var("METRILARK_TEST_STEP9_PASSWORD").unwrap());
    install(ACCESS, &Uuid::new_v4().simple().to_string());
    install(KEY, &Uuid::new_v4().simple().to_string());
    install(UNUSED, &Uuid::new_v4().simple().to_string());
    if ordered {
        install(
            READER,
            &fs::read_to_string("/run/secrets/replay-reader").unwrap(),
        );
        let collector = Uuid::new_v4().simple().to_string();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "ALTER ROLE cp_collector PASSWORD '{collector}'"
        )))
        .execute(admin)
        .await
        .unwrap();
        install(COLLECTOR, &collector);
    }
    let doc = manifest();
    let bytes = serde_json::to_vec(&doc).unwrap();
    let identity = CopyDetails::from_done(&doc).unwrap().audit_identity(&bytes);
    let bucket = Bucket::checkpoint(bytes);
    let journal = crate::archive_run::journal_pair().await;
    let read = async || {
        let mut lead = CursorLead::take(&journal).await.unwrap();
        let facts = lead.facts().await.unwrap();
        lead.release().await;
        facts
    };
    let original = read().await;
    assert_eq!(original.cursor_position.unwrap().seq, 202);
    let mut prior = history(admin, "12").await;
    for stream in ["changed", "ambiguous"] {
        let reply = command(
            name,
            since,
            bucket.port,
            "before-replay",
            stream,
            Some("restore_copy_checkpoint_mismatch"),
        )
        .await;
        assert_eq!(reply["phase"], "before_replay_preflight");
        assert_eq!(reply["sub_steps"][0]["details"], identity);
        assert!(reply.get("attempt").is_none());
        prior.push(reply);
        assert_eq!(history(admin, "12").await, prior);
        assert_eq!(read().await, original);
    }
    let mut leader = CursorLead::take(&journal).await.unwrap();
    let busy = command(
        name,
        since,
        bucket.port,
        "before-replay",
        "main",
        Some("restore_worker_running"),
    )
    .await;
    assert!(busy.get("attempt").is_none());
    prior.push(busy);
    assert_eq!(history(admin, "12").await, prior);
    assert_eq!(leader.facts().await.unwrap(), original);
    leader.release().await;
    let reply = command(name, since, bucket.port, "before-replay", "main", None).await;
    assert_eq!(reply["phase"], "before_replay");
    let steps = &reply["sub_steps"];
    assert_eq!(steps[0]["details"], identity);
    assert_eq!(steps[1]["details"]["matched"], true);
    assert_eq!(steps[2]["reason"], "not_requested");
    assert_eq!(steps[4]["details"]["action"], "written");
    let rows = history(admin, "12").await;
    assert_eq!(rows.len(), prior.len() + 2);
    assert_eq!(&rows[..prior.len()], prior);
    let pending = &rows[prior.len()];
    assert_eq!(pending["pending"], true);
    assert_eq!(pending["attempt"], reply["attempt"]);
    assert_eq!(rows.last(), Some(&reply));
    assert!(
        cp.ch_before_replay_done(COPY, since, &identity)
            .await
            .unwrap()
    );
    assert!(cp.begin_verify(since).await.is_err());
    let current = read().await;
    let pos = current.cursor_position.unwrap();
    assert_eq!((pos.txid, pos.seq), (150, 150));
    assert_eq!(current.cursor_closed_h, original.cursor_closed_h);
    assert_eq!(current.highwater_position, original.highwater_position);
    prior = rows;
    if !ordered {
        // The complete before_replay on record refuses a second rollback even
        // before the worker ran: the audit trail, not the watermark, decides.
        let again = command(
            name,
            since,
            bucket.port,
            "before-replay",
            "main",
            Some("replay_already_done"),
        )
        .await;
        assert_eq!(again["phase"], "before_replay_preflight");
        assert!(again.get("attempt").is_none());
        prior.push(again);
        assert_eq!(history(admin, "12").await, prior);
        let pos = read().await.cursor_position.unwrap();
        assert_eq!((pos.txid, pos.seq), (150, 150));
        // The window opens at `since` (the step 1 row) or a later step 3a, both
        // before the complete row above. A rerun typed with another
        // start time, earlier or later, meets the same complete row.
        for typed in [
            since - Duration::from_secs(1),
            since + Duration::from_secs(1),
        ] {
            let other = command(
                name,
                typed,
                bucket.port,
                "before-replay",
                "main",
                Some("replay_already_done"),
            )
            .await;
            assert_eq!(other["phase"], "before_replay_preflight");
            assert_eq!(
                other["started_at"]
                    .as_str()
                    .unwrap()
                    .parse::<DateTime<Utc>>()
                    .unwrap(),
                typed
            );
            assert!(other.get("attempt").is_none());
            prior.push(other);
            assert_eq!(history(admin, "12").await, prior);
            let pos = read().await.cursor_position.unwrap();
            assert_eq!((pos.txid, pos.seq), (150, 150));
        }
    }
    let after = async |code: Option<&str>| {
        command(name, since, bucket.port, "after-replay", "main", code).await
    };
    let frozen = read().await;
    let early = after(Some("replay_not_caught_up")).await;
    assert!(early.get("attempt").is_none());
    prior.push(early);
    assert_eq!(history(admin, "12").await, prior);
    assert_eq!(read().await, frozen);
    let until = Box::pin(replay(cp, since)).await;
    let caught = read().await;
    assert_eq!(caught.cursor_processed_until, Some(until));
    assert_eq!(caught.cursor_position.unwrap().seq, 202);
    if !ordered {
        let late = command(
            name,
            since,
            bucket.port,
            "before-replay",
            "main",
            Some("replay_already_done"),
        )
        .await;
        assert_eq!(late["phase"], "before_replay_preflight");
        assert!(late.get("attempt").is_none());
        prior.push(late);
        assert_eq!(history(admin, "12").await, prior);
        assert_eq!(read().await, caught);
    }
    let final_report = after(None).await;
    let steps = &final_report["sub_steps"];
    assert_eq!(steps[0]["details"], identity);
    let days = u64::from(ordered);
    assert_eq!(steps[3]["details"]["closed_before_cut"], days);
    assert_eq!(steps[3]["details"]["to_rebuild"], days);
    for i in [4, 6, 7] {
        assert_eq!(steps[i]["details"]["days"], days);
    }
    for i in [1, 5, 8] {
        assert_eq!(
            steps[i]["details"]["processed_until"]
                .as_str()
                .unwrap()
                .parse::<DateTime<Utc>>()
                .unwrap(),
            until
        );
    }
    let rows = history(admin, "12").await;
    assert_eq!(rows.len(), prior.len() + 2);
    assert_eq!(&rows[..prior.len()], prior);
    assert_eq!(rows[prior.len()]["pending"], true);
    assert_eq!(rows[prior.len()]["attempt"], final_report["attempt"]);
    assert_eq!(rows.last(), Some(&final_report));
    assert_eq!(read().await, caught);
    assert!(cp.begin_verify(since).await.is_err());
    assert!(cp.release(since, false).await.is_err());
    journal.close().await;
    if ordered {
        for path in [READER, COLLECTOR] {
            fs::remove_file(path).unwrap();
        }
    }
    if !ordered {
        fs::remove_file(MAINT).unwrap();
    }
    for path in [JOURNAL, ACCESS, KEY, UNUSED] {
        fs::remove_file(path).unwrap();
    }
    writeln!(std::io::stdout().lock(), "restore checkpoint resume passed").unwrap();
}

// The journal publishes degraded mode (no standby). Use the same cycle
// and clock as the worker, including its leader, write barrier and CAS.
async fn replay(cp: &Failover, since: DateTime<Utc>) -> DateTime<Utc> {
    use metrilark_processing::{
        BatchProfile, CycleDeps, InFlightGate, RestartTracker, WATERMARK_LAG, WatermarkRing,
        run_once,
        write::{AnalyticsWriter, WriteStopAfter},
    };
    use sqlx::{Connection, PgConnection};
    let reader = "/run/secrets/replay-reader";
    let writer = "/run/secrets/replay-writer";
    let db = env::var("METRILARK_TEST_STEP9_DATABASE").unwrap();
    assert!(db.starts_with("step9_"));
    let options = PgConnectOptions::new_without_pgpass()
        .host("127.0.0.1")
        .port(5444)
        .username("worker_reader")
        .database(&db)
        .password(&fs::read_to_string(reader).unwrap());
    let client = clickhouse::Client::default()
        .with_url("http://127.0.0.1:8123")
        .with_database(database())
        .with_user("replay_writer")
        .with_password(fs::read_to_string(writer).unwrap());
    for path in [reader, writer] {
        fs::remove_file(path).unwrap();
    }
    // The watermark is deliberately behind server time. Do not write it
    // directly or forge a start date to make after-replay pass.
    if let Ok(delay) = (since + WATERMARK_LAG + Duration::from_secs(1) - Utc::now()).to_std() {
        assert!(delay <= WATERMARK_LAG + Duration::from_secs(2));
        tokio::time::sleep(delay).await;
    }

    let profile = BatchProfile::default().validated().unwrap();
    let registry = cp.registry_snapshot().await.unwrap();
    assert!(registry.known_projects.contains(&id(8)));
    let writer = AnalyticsWriter::new(client);
    let cycle = async || {
        let mut worker = PgConnection::connect_with(&options).await.unwrap();
        let result = Box::pin(run_once(CycleDeps {
            journal: &mut worker,
            writer: &writer,
            profile,
            stream: "main",
            degraded: None,
            registry: &registry,
            orphans: None,
            safeguard: None,
            watermark: &mut WatermarkRing::new(),
            last_checkpoint_at: &mut None,
            gate: &InFlightGate::new(profile),
            stop_after: WriteStopAfter::Checkpoint,
            restarts: &mut RestartTracker::new(),
        }))
        .await;
        worker.close().await.unwrap();
        result
    };
    use metrilark_processing::{BarrierError, CycleError};
    // A standalone journal has no standby. An expired publication must
    // prevent the first write, even if the previous mode was degraded.
    super::super::worker::fault("publication").await;
    assert!(matches!(
        cycle().await,
        Err(CycleError::Barrier(BarrierError::NullLsn))
    ));
    super::super::worker::fault("undo-publication").await;
    let receipt = cycle().await.unwrap();
    assert_eq!(receipt.row_count, 2);
    assert_eq!((receipt.from_seq, receipt.to_seq), (Some(150), Some(202)));
    assert!(receipt.is_advancing_prefix() && receipt.checkpoint_written);
    assert!(receipt.processed_until >= since);
    receipt.processed_until
}

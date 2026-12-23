//! journal.event format 1 with exact typed columns; atomic refusals.
use crate::support::{
    Batch, Event, ORGANIZATION, PROJECT, admin, count_event_keys, count_events, engine_error,
    environment, event_id, event_leaf, exec, harness, production, write_now,
};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use metrilark_ingestion::journal_pg::{
    DurabilityBarrier, EngineError, EventGroup, EventKeyInsert, InsertPlan, KeyRequest,
    PayloadFormat, Persistence, Reason, RecordInsert, TestHooks, WriteRequest,
};
use sqlx::Row;
use tokio::time::Instant;

const PAYLOAD: &[u8] = br#"{"name":"checkout","occurred_at":1763380800000,"project_tz":"Europe/Berlin","config_version":3,"redacted_rules":{},"redacted_keys":{},"removed_keys":[]}"#;

fn exact_record(environment: uuid::Uuid, id: &str, analytic_date: NaiveDate) -> RecordInsert {
    RecordInsert {
        organization_id: ORGANIZATION,
        project_id: PROJECT,
        environment_id: environment,
        env_kind: 2,
        source_class: 2,
        bill_class: 3,
        event_id: id.to_owned(),
        generation: 7,
        analytic_date,
        tariff_rules_version: 42,
        schema_version: 3,
        cleaner_version: 2,
        payload_format: PayloadFormat::V1,
        batch_index: 0,
        late: true,
        clock_skew: true,
        has_business_key: false,
        payload: PAYLOAD.to_vec(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn payload_format_1_record_roundtrips_exact_columns() {
    let admin = admin().await;
    let harness = harness(1, production(), TestHooks::default()).await;
    let (env, id) = (environment(), event_id("format1"));
    let request = WriteRequest {
        body_completed: Instant::now(),
        origin: harness.origin,
        keys: KeyRequest {
            events: vec![EventGroup {
                environment_id: env,
                source_class: 2,
                event_ids: vec![id.clone()],
            }],
            businesses: vec![],
        },
        barrier: DurabilityBarrier::Required,
    };
    let key_id = id.clone();
    let outcome = harness
        .engine
        .write(request, move |input| -> Result<InsertPlan<()>, ()> {
            assert!(input.matches.events.is_empty());
            Ok(InsertPlan {
                output: (),
                event_keys: vec![EventKeyInsert {
                    environment_id: env,
                    source_class: 2,
                    event_id: key_id.clone(),
                    organization_id: ORGANIZATION,
                    fp_tag: [0x33; 16],
                    kid: 1,
                    fp_v: 1,
                    cleaner_version: 2,
                }],
                business_keys: vec![],
                records: vec![exact_record(env, &key_id, input.received_at.date_naive())],
            })
        })
        .await
        .expect("ACK");
    let row = sqlx::query("SELECT accepted_at, organization_id, project_id, environment_id, env_kind, source_class, bill_class, generation, analytic_date, tariff_rules_version, schema_version, cleaner_version, payload_format, batch_index, record_bytes, late, clock_skew, has_business_key, payload, seq, txid::text FROM journal.event WHERE event_id = $1")
        .bind(&id)
        .fetch_one(&admin)
        .await
        .expect("stored record");
    let received_at = outcome.received_at;
    let expected = exact_record(env, &id, received_at.date_naive());
    assert_eq!(
        row.get::<DateTime<Utc>, _>(0),
        received_at,
        "accepted_at = primary received_at, microseconds"
    );
    assert_eq!(
        (
            row.get::<uuid::Uuid, _>(1),
            row.get::<uuid::Uuid, _>(2),
            row.get::<uuid::Uuid, _>(3)
        ),
        (expected.organization_id, expected.project_id, env)
    );
    assert_eq!(
        (
            row.get::<i16, _>(4),
            row.get::<i16, _>(5),
            row.get::<i16, _>(6)
        ),
        (2, 2, 3)
    );
    assert_eq!(
        (
            row.get::<i64, _>(7),
            row.get::<NaiveDate, _>(8),
            row.get::<i32, _>(9)
        ),
        (7, expected.analytic_date, 42)
    );
    assert_eq!(
        (
            row.get::<i16, _>(10),
            row.get::<i16, _>(11),
            row.get::<i16, _>(12),
            row.get::<i16, _>(13)
        ),
        (3, 2, 1, 0)
    );
    assert_eq!(
        row.get::<i32, _>(14),
        i32::try_from(PAYLOAD.len() + 120).expect("bytes"),
        "record_bytes = payload + 120"
    );
    assert_eq!(
        (
            row.get::<bool, _>(15),
            row.get::<bool, _>(16),
            row.get::<bool, _>(17)
        ),
        (true, true, false)
    );
    assert_eq!(
        row.get::<Vec<u8>, _>(18),
        PAYLOAD,
        "payload bytes of format 1 unchanged"
    );
    let seq: i64 = row.get(19);
    assert!(
        (1..=1_099_511_627_776).contains(&seq),
        "seq from IDENTITY in R(1)"
    );
    assert!(!row.get::<String, _>(20).is_empty(), "txid from DEFAULT");
    let key_at: DateTime<Utc> =
        sqlx::query_scalar("SELECT accepted_at FROM journal.dedup_event_key WHERE event_id = $1")
            .bind(&id)
            .fetch_one(&admin)
            .await
            .expect("key");
    assert_eq!(key_at, received_at, "key and record share received_at");
    assert_eq!(outcome.records_inserted, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn missing_partition_and_foreign_origin_refused() {
    let admin = admin().await;
    let mut harness = harness(1, production(), TestHooks::default()).await;
    // Foreign or stale origin: admission closed before any write.
    let id = event_id("foreign");
    let real = harness.origin;
    harness.origin.epoch += 1;
    let error =
        engine_error(write_now(&harness, &Batch::new(environment(), vec![Event::new(&id)])).await);
    assert_eq!(error, EngineError::AdmissionClosed);
    assert_eq!(
        (error.disposition().reason, error.disposition().persistence),
        (Reason::AdmissionClosed, Persistence::NotWritten)
    );
    harness.origin = real;
    // Missing event partition: keys inserted earlier in the same transaction roll back too.
    let leaf = event_leaf();
    let hour: DateTime<Utc> = NaiveDateTime::parse_from_str(
        &format!("{}0000", &leaf["e3_event_".len()..]),
        "%Y%m%d%H%M%S",
    )
    .expect("leaf hour")
    .and_utc();
    exec(
        &admin,
        &format!("ALTER TABLE journal.event DETACH PARTITION journal.\"{leaf}\""),
    )
    .await
    .expect("detach");
    let id = event_id("nopart");
    let result = write_now(&harness, &Batch::new(environment(), vec![Event::new(&id)])).await;
    let attach = format!(
        "ALTER TABLE journal.event ATTACH PARTITION journal.\"{leaf}\" FOR VALUES FROM ('{}') TO ('{}')",
        hour.to_rfc3339(),
        (hour + Duration::hours(1)).to_rfc3339()
    );
    exec(&admin, &attach).await.expect("re-attach");
    let error = engine_error(result);
    assert_eq!(error, EngineError::PartitionMissing);
    assert_eq!(error.disposition().reason, Reason::PartitionMissing);
    assert_eq!(
        (
            count_events(&admin, &id).await,
            count_event_keys(&admin, &id).await
        ),
        (0, 0),
        "atomic keys + journal"
    );
}

//! 4-07 S16: restore step 9 against a live migrated control plane
//! (`scripts/ci.sh --only integration`) under the real logins: the
//! 7-argument `ledger_restore_gap` dispatch and `ledger_archive_load`.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;

#[path = "restore_step9_live/archive_bucket.rs"]
mod archive_bucket;
#[path = "restore_step9_live/archive_http.rs"]
mod archive_http;
#[path = "restore_step9_live/archive_pitr.rs"]
mod archive_pitr;
#[path = "restore_step9_live/archive_run.rs"]
mod archive_run;
#[path = "restore_step9_live/ledger_comparison.rs"]
mod ledger_comparison;
#[path = "restore_step9_live/pg_rows.rs"]
mod pg_rows;

use chrono::{DateTime, Duration, DurationRound, NaiveDate, Utc};
use fixture::Database;
use metrilark_metering::OrganizationScope;
use metrilark_metering::archive::{ARCHIVE_FORMAT, object_key};
use metrilark_ops::restore::cp_restore::ledger::archive_load::{
    ArchiveLoadError, ArchiveLoader, CpArchiveLoader, VerifiedDay, verify_day,
};
use metrilark_ops::restore::cp_restore::ledger::gap::{
    CpGapWriter, GapCorrection, GapError, GapKey, GapProof, GapSink, HeldCursor, Receipt,
    proof_document,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

fn variable(key: &str) -> Option<String> {
    std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok()
}

/// The role gets the superuser's password for the test and logs in for
/// real, so `session_user` is the role.
async fn login(db: &PgPool, role: &str) -> PgPool {
    let password = variable("PASSWORD").expect("METRILARK__CONTROL_DB__PASSWORD");
    login_with(db, role, &password).await
}

/// Roles are cluster-wide: the password changes under the fixture's setup
/// lock, or a parallel `ALTER ROLE` of another test process fails this one
/// with "tuple concurrently updated".
async fn login_with(db: &PgPool, role: &str, password: &str) -> PgPool {
    fixture::set_role_password(role, password).await;
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .expect("database");
    let options = PgConnectOptions::new()
        .host(&variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()))
        .port(variable("PORT").map_or(5432, |port| port.parse().expect("port")))
        .username(role)
        .password(password)
        .database(&database);
    PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap_or_else(|error| panic!("{role} pool: {error}"))
}

async fn execute(db: &PgPool, sql: &'static str) {
    sqlx::query(sql).execute(db).await.expect(sql);
}

async fn count(db: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db).await.expect(sql)
}

// The registered host checks retention against its own clock.
fn fixture_day() -> NaiveDate {
    std::env::var("METRILARK_TEST_STEP9_DAY")
        .unwrap_or_else(|_| "2026-01-01".to_owned())
        .parse()
        .expect("fixture day")
}

fn fixture_hour(hour: u32) -> DateTime<Utc> {
    fixture_day().and_hms_opt(hour, 0, 0).unwrap().and_utc()
}

/// A restored ledger without an ordinary certificate, sealed to 11:00.
async fn restored_cursor(db: &PgPool) {
    execute(db, "DELETE FROM public.ledger_cursor").await;
    sqlx::query("INSERT INTO public.ledger_cursor (dataset_id,activation_id,epoch,txid,seq,sealed_until) VALUES ('00000000-0000-0000-0000-000000000051','00000000-0000-0000-0000-000000000052',1,150,150,$1)").bind(fixture_hour(11)).execute(db).await.unwrap();
}

fn id(value: u128) -> Uuid {
    Uuid::from_u128(value)
}

fn proof(hour: DateTime<Utc>) -> GapProof {
    GapProof {
        operation_id: id(70),
        ordinary_certificate_id: id(71),
        held: HeldCursor {
            dataset_id: id(0x51),
            activation_id: id(0x52),
            epoch: 1,
            txid: Some(150),
            seq: Some(150),
        },
        actuals: Receipt {
            id: id(72),
            sha256: [0xa1; 32],
        },
        source: Receipt {
            id: id(73),
            sha256: [0xb2; 32],
        },
        exposure: Receipt {
            id: id(74),
            sha256: [0xc3; 32],
        },
        scope: OrganizationScope::All,
        from_hour: hour,
        to_hour: hour + Duration::hours(1),
        h0_hour: None,
    }
}

fn correction(hour: DateTime<Utc>) -> GapCorrection {
    GapCorrection {
        key: GapKey {
            organization_id: id(1),
            project_id: id(11),
            env_kind: "production".into(),
            source_class: "public_browser".into(),
            hour_utc: hour,
        },
        units: 4,
        expected_cp_units: -1,
        source_units: 3,
        retained_overlap_units: 0,
    }
}

fn sqlstate(result: Result<Uuid, GapError>) -> (&'static str, String) {
    match result {
        Err(GapError::Dispatch { class, sqlstate }) => (class, sqlstate),
        other => panic!("expected a dispatch refusal, got {other:?}"),
    }
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL (METRILARK__CONTROL_DB__*)"]
async fn ledger_restore_gap_actual_login_dispatch() {
    let database = Database::new().await;
    let db = &database.admin;
    restored_cursor(db).await;
    // Only the 7-argument helper exists: no old overload to fall back to.
    let overloads = count(db, "SELECT count(*) FROM pg_proc WHERE proname='ledger_restore_gap' AND pronamespace='public'::regnamespace").await;
    let seven = count(db, "SELECT count(*) FROM pg_proc WHERE proname='ledger_restore_gap' AND pronamespace='public'::regnamespace AND pronargs=7").await;
    assert_eq!((overloads, seven), (1, 1));
    let hour = (Utc::now() - Duration::hours(2))
        .duration_trunc(Duration::hours(1))
        .expect("hour");
    let gap = correction(hour);
    let document = proof_document(&proof(hour), &gap).expect("proof");

    // Another restore login has no EXECUTE; the superuser is not the caller.
    let failover = login(db, "cp_failover").await;
    let denied = CpGapWriter::new(failover.clone())
        .restore_gap(&gap, &document)
        .await;
    assert_eq!(sqlstate(denied), ("db_permission_denied", "42501".into()));
    let admin = CpGapWriter::new(db.clone())
        .restore_gap(&gap, &document)
        .await;
    assert_eq!(sqlstate(admin).1, "42501");

    // The real login reaches the body, which refuses without a certificate.
    let restore = login(db, "cp_restore").await;
    let body = CpGapWriter::new(restore.clone())
        .restore_gap(&gap, &document)
        .await;
    assert_eq!(sqlstate(body), ("db_error", "22023".into()));
    let written = count(db, "SELECT (SELECT count(*) FROM public.usage_adjustment) + (SELECT count(*) FROM public.ledger_restore_gap_operation)").await;
    assert_eq!(written, 0);
    failover.close().await;
    restore.close().await;
}

/// One archived day of an organization the restored base does not know.
fn archived_day() -> VerifiedDay {
    archived_day_for(id(0xdead), id(0xbeef))
}

fn archived_day_for(organization: Uuid, environment: Uuid) -> VerifiedDay {
    let day = fixture_day().succ_opt().unwrap();
    let object = json!({
        "format": ARCHIVE_FORMAT,
        "day": day,
        "usage": [{
            "organization_id": organization, "environment_id": environment,
            "env_kind": "production", "source_class": "public_browser", "bill_class": "billable",
            "tariff_rules_version": 1, "hour_utc": fixture_hour(10) + Duration::days(1), "units": 5,
        }],
        "adjustments": [],
    })
    .to_string()
    .into_bytes();
    let sha256: String = Sha256::digest(&object)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let done = json!({
        "format": ARCHIVE_FORMAT, "day": day, "object": object_key(day),
        "sha256": sha256, "bytes": object.len(), "usage_rows": 1, "adjustment_rows": 0,
        "done_at": fixture_hour(2) + Duration::days(2),
    });
    verify_day(day, done.to_string().as_bytes(), &object).expect("verified")
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL (METRILARK__CONTROL_DB__*)"]
async fn restore_step9_archive_load_under_cp_restore() {
    let database = Database::new().await;
    let db = &database.admin;
    restored_cursor(db).await;
    let day = archived_day();
    let restore = login(db, "cp_restore").await;
    let mut loader = CpArchiveLoader::new(restore.clone());
    // Without the maintenance pause the helper refuses and writes nothing.
    let unpaused = loader.load(&day).await;
    assert!(
        matches!(unpaused, Err(ArchiveLoadError::Load { .. })),
        "{unpaused:?}"
    );
    execute(db, "INSERT INTO public.maintenance_pause (job,reason,actor) VALUES ('all','restore_step9','test')").await;
    // The lost organization's hour becomes one ledger_gap; a repeat adds none.
    for _ in 0..2 {
        let loaded = loader.load(&day).await.expect("load");
        assert_eq!((loaded.inserted, loaded.skipped), (0, 1));
        let gaps = count(db, "SELECT count(*) FROM public.ledger_gap WHERE organization_id IS NULL AND actor='ledger_archive_load'").await;
        assert_eq!(gaps, 1);
    }
    // Another login never reaches the body.
    let failover = login(db, "cp_failover").await;
    let denied = CpArchiveLoader::new(failover.clone()).load(&day).await;
    assert_eq!(
        denied,
        Err(ArchiveLoadError::Load {
            day: day.day,
            class: "db_permission_denied"
        })
    );
    failover.close().await;
    restore.close().await;
}

async fn populated_hours(db: &PgPool) -> metrilark_metering::HourlyEvidenceRequest {
    restored_cursor(db).await;
    let mut tx = db.begin().await.unwrap();
    let user = Uuid::new_v4();
    sqlx::query("INSERT INTO public.\"user\"(id) VALUES($1)")
        .bind(user)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO organization(id,name,created_by) VALUES($1,'Hourly sample',$2)")
        .bind(id(7))
        .bind(user)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO membership(organization_id,user_id,role) VALUES($1,$2,'owner')")
        .bind(id(7))
        .bind(user)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO project(id,organization_id,name,timezone) VALUES($1,$2,'Hourly','UTC')",
    )
    .bind(id(8))
    .bind(id(7))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO environment(id,project_id,kind,hostname_filter_enabled) VALUES($1,$2,'production',true)").bind(id(9)).bind(id(8)).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO plan_version(organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit) SELECT $1,1,'2025-11-01','2025-11-01',id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit FROM plan WHERE id='trial'").bind(id(7)).execute(&mut *tx).await.unwrap();
    let from_hour = fixture_hour(11);
    let to_hour = from_hour + Duration::hours(2);
    sqlx::query("INSERT INTO usage_open VALUES($1,$2,'production','public_browser','billable',1,$3,3),($1,$2,'production','public_browser','bot',1,$3,45),($1,$2,'production','public_browser','billable',1,$4,90)").bind(id(7)).bind(id(9)).bind(from_hour+Duration::hours(1)).bind(to_hour).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO usage_ledger VALUES($1,$2,'production','public_browser','billable',1,$3,12,now())").bind(id(7)).bind(id(9)).bind(from_hour).execute(&mut *tx).await.unwrap();
    for (kind, hour, units) in [
        ("late", Some(from_hour), 3),
        ("correction", Some(from_hour), -2),
        ("credit", None, -10),
    ] {
        sqlx::query("INSERT INTO usage_adjustment(organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,window_start,units,kind,reason,actor,ref) VALUES($1,$2,'production','public_browser','billable',1,$3,$6,$4,$5,'fixture','fixture','{}')").bind(id(7)).bind(id(9)).bind(hour).bind(units).bind(kind).bind(fixture_day()).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    hours_request()
}

fn hours_request() -> metrilark_metering::HourlyEvidenceRequest {
    let from_hour = fixture_hour(11);
    let to_hour = from_hour + Duration::hours(2);
    metrilark_metering::HourlyEvidenceRequest {
        operation_id: id(55),
        dataset_id: id(0x51),
        activation_id: id(0x52),
        epoch: 1,
        organization_scope: OrganizationScope::All,
        from_hour,
        to_hour,
    }
}

/// The restore operator must never inherit the worker's ledger_writer login.
#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn worker_reads_an_exact_hourly_cut_without_credits_or_foreign_access() {
    use metrilark_metering::restore_capture::{self, Totals};
    let database = Database::new().await;
    let db = &database.admin;
    let mut request = populated_hours(db).await;
    let restore = login(db, "cp_restore").await;
    assert!(restore_capture::capture(&restore, &request).await.is_err());
    let writer = login(db, "ledger_writer").await;
    assert_worker_stream(&writer, &restore, &request).await;
    restore.close().await;
    let snap = restore_capture::capture(&writer, &request).await.unwrap();
    assert_eq!(snap.cut, Some((150, 150)));
    assert_eq!(snap.rows.len(), 2);
    let mut hours = snap.rows.iter();
    let (key, first) = hours.next().unwrap();
    assert_eq!(
        (key.organization, key.project, key.hour),
        (id(7), id(8), request.from_hour)
    );
    assert_eq!(
        first,
        &Totals {
            sealed: 12,
            open: 0,
            late: 3,
            correction: -2
        }
    );
    assert_eq!(hours.next().unwrap().1.open, 3);
    assert!(snap.production.contains(&id(9)));
    assert_eq!(
        snap.digest,
        restore_capture::capture(&writer, &request)
            .await
            .unwrap()
            .digest
    );
    use metrilark_ops::restore::verify::ledger::WorkerSection;
    let section =
        WorkerSection::from_capture(restore_capture::capture(&writer, &request).await.unwrap())
            .unwrap();
    assert_eq!(section.receipt.digest, snap.digest);
    assert_eq!(section.actuals.rows[0].key.project_id, id(8));
    let mut tampered = restore_capture::capture(&writer, &request).await.unwrap();
    tampered.rows.clear();
    assert!(WorkerSection::from_capture(tampered).is_none());
    request.operation_id = Uuid::new_v4();
    assert_ne!(
        snap.digest,
        restore_capture::capture(&writer, &request)
            .await
            .unwrap()
            .digest
    );
    request.activation_id = Uuid::new_v4();
    assert!(restore_capture::capture(&writer, &request).await.is_err());
    writer.close().await;
}

async fn assert_worker_stream(
    writer: &PgPool,
    restore: &PgPool,
    request: &metrilark_metering::HourlyEvidenceRequest,
) {
    use metrilark_ingestion::budget_sampler::seed::{
        Closed, Record, sink_actor::verification::Part,
    };
    use metrilark_ops::restore::{
        core::adjudication::Position, verify::ledger::transport::send_worker,
    };
    use tokio::{io::AsyncReadExt, net::UnixStream};
    for (pool, seq, expected) in [
        (restore, Some(150), Err(Closed::CpUnavailable)),
        (writer, None, Err(Closed::SourceChanged)),
        (writer, Some(149), Err(Closed::SourceChanged)),
        (writer, Some(151), Err(Closed::SourceChanged)),
        (writer, Some(150), Ok(())),
    ] {
        let (socket, mut peer) = UnixStream::pair().unwrap();
        let mut bytes = Vec::new();
        let (sent, received) = tokio::join!(
            send_worker(
                socket,
                pool,
                request,
                seq.map(|seq| Position { txid: 150, seq })
            ),
            peer.read_to_end(&mut bytes)
        );
        received.unwrap();
        assert_eq!(sent, expected);
        if sent.is_err() {
            assert!(bytes.is_empty());
            continue;
        }
        let rows: Vec<_> = bytes
            .split_inclusive(|c| *c == b'\n')
            .map(|line| serde_json::from_slice::<Record>(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 5);
        assert!(
            matches!(&rows[0],Record::VerificationPart{part} if matches!(&**part, Part::Cp{binding, cut,..} if binding.operation_id == request.operation_id && cut.position.map(|p| p.seq) == seq))
        );
        assert!(
            matches!(&rows[1],Record::VerificationPart{part} if matches!(**part, Part::Production{id: env} if env == id(9)))
        );
        assert!(
            matches!(&rows[2],Record::VerificationPart{part} if matches!(**part, Part::Actual{open:0,sealed:12,late:3,correction:-2,..}))
        );
        assert!(
            matches!(&rows[3],Record::VerificationPart{part} if matches!(**part, Part::Actual{open:3,sealed:0,late:0,correction:0,..}))
        );
        assert!(matches!(rows[4], Record::VerificationSeal { rows: 4, .. }));
    }
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn worker_empty_cut_requires_a_matching_origin_and_no_billable_rows_in_range() {
    use metrilark_ingestion::budget_sampler::seed::{
        Closed, Record, sink_actor::verification::Part,
    };
    use metrilark_metering::restore_capture::{CaptureError, capture};
    use metrilark_ops::restore::{
        core::adjudication::Position, verify::ledger::transport::send_worker,
    };
    use tokio::{io::AsyncReadExt, net::UnixStream};

    let database = Database::new().await;
    let db = &database.admin;
    let charged = populated_hours(db).await;
    let mut empty = charged.clone();
    empty.to_hour = charged.from_hour;
    empty.from_hour = charged.from_hour - Duration::hours(1);
    let writer = login(db, "ledger_writer").await;
    let previous = capture(&writer, &empty)
        .await
        .expect("nonempty cut with empty hour");
    assert_eq!(previous.cut, Some((150, 150)));
    assert!(previous.rows.is_empty());

    execute(db, "DELETE FROM public.ledger_cursor").await;
    assert!(matches!(
        capture(&writer, &empty).await,
        Err(CaptureError::Unavailable)
    ));
    execute(db, "INSERT INTO public.ledger_cursor(dataset_id,activation_id,epoch,txid,seq) VALUES ('00000000-0000-0000-0000-000000000051','00000000-0000-0000-0000-000000000052',1,NULL,NULL)").await;
    let snap = capture(&writer, &empty).await.expect("confirmed empty cut");
    assert_eq!(snap.cut, None);
    assert!(snap.rows.is_empty());
    assert_eq!(snap.production, previous.production);
    assert_ne!(snap.digest, previous.digest);
    for (dataset_id, activation_id, epoch) in [
        (id(123), empty.activation_id, empty.epoch),
        (empty.dataset_id, id(456), empty.epoch),
        (empty.dataset_id, empty.activation_id, empty.epoch + 1),
    ] {
        let wrong = metrilark_metering::HourlyEvidenceRequest {
            dataset_id,
            activation_id,
            epoch,
            ..empty.clone()
        };
        assert!(matches!(
            capture(&writer, &wrong).await,
            Err(CaptureError::Unavailable)
        ));
    }
    assert!(matches!(
        capture(&writer, &charged).await,
        Err(CaptureError::Unavailable)
    ));
    for (request, through, expected) in [
        (&charged, None, Err(Closed::CpUnavailable)),
        (
            &empty,
            Some(Position {
                txid: 150,
                seq: 150,
            }),
            Err(Closed::SourceChanged),
        ),
        (&empty, None, Ok(())),
    ] {
        let (socket, mut peer) = UnixStream::pair().unwrap();
        let mut bytes = Vec::new();
        let (sent, received) = tokio::join!(
            send_worker(socket, &writer, request, through),
            peer.read_to_end(&mut bytes)
        );
        received.unwrap();
        assert_eq!(sent, expected);
        if sent.is_err() {
            assert!(bytes.is_empty());
            continue;
        }
        let parts: Vec<_> = bytes
            .split_inclusive(|c| *c == b'\n')
            .map(|line| serde_json::from_slice::<Record>(line).unwrap())
            .collect();
        assert_eq!(parts.len(), 3);
        assert!(matches!(&parts[0], Record::VerificationPart { part }
            if matches!(&**part, Part::Cp { binding, cut, snapshot }
                if binding.operation_id == empty.operation_id && cut.position.is_none() && *snapshot == snap.digest)));
        assert!(matches!(&parts[1], Record::VerificationPart { part }
            if matches!(**part, Part::Production { id: env } if env == id(9))));
        assert!(matches!(parts[2], Record::VerificationSeal { rows: 2, .. }));
    }
    writer.close().await;
}

/// Obtain a normal certificate from the existing producer login before
/// invoking any restore helpers. The journal inputs here are synthetic.
async fn ordinary_seal(writer: &PgPool, hour: DateTime<Utc>) -> Uuid {
    let processed = hour + Duration::minutes(10);
    let doc = json!({
        "kind":"ordinary_seal","proof_version":1,
        "dataset_id":id(0x51),"activation_id":id(0x52),"epoch":1,
        "cursor_txid":150,"cursor_seq":150,"journal_cycle_id":id(101),
        "anchor_t_k":processed+Duration::seconds(31),"anchor_x_k":"150","observed_h":"155",
        "processed_until":processed,"ordinary_until":hour,
        "journal_exposure_state":"known_clear","journal_exposure_cycle_id":id(101),
        "journal_exposure_floor_p":hour,"journal_exposure_continuity_id":id(102),
        "journal_exposure_sha256":"a2".repeat(32)
    });
    sqlx::query_scalar("SELECT public.ledger_record_ordinary_seal($1)")
        .bind(doc)
        .fetch_one(writer)
        .await
        .expect("ordinary seal")
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn restore_gap_applies_once_and_refuses_a_changed_preimage() {
    use metrilark_metering::{CoveredEvidence, HourlyEvidence, HourlyRow, SourceCut};
    use metrilark_ops::restore::cp_restore::ledger::gap::{
        ControlPlaneActuals, actuals_sha256, evidence_request, restore_gaps, source_sha256,
    };
    let database = Database::new().await;
    let db = &database.admin;
    let req = populated_hours(db).await;
    let writer = login(db, "ledger_writer").await;
    let hour = req.from_hour + Duration::hours(1);
    let mut p = proof(hour);
    p.ordinary_certificate_id = ordinary_seal(&writer, hour).await;
    writer.close().await;
    p.h0_hour = Some(hour);
    let key = GapKey {
        organization_id: id(7),
        project_id: id(8),
        ..correction(hour).key
    };
    let mut cp = ControlPlaneActuals {
        net: [(key.clone(), 3)].into(),
        overlap: [(key.clone(), 2)].into(),
    };
    let c = CoveredEvidence {
        request: evidence_request(&p),
        source_cut: SourceCut {
            dataset_id: req.dataset_id,
            activation_id: req.activation_id,
            epoch: 1,
            txid: Some(200),
            seq: Some(200),
        },
        source_snapshot_id: "201:201:".into(),
        rows: vec![HourlyRow {
            organization_id: id(7),
            project_id: id(8),
            env_kind: "production".into(),
            source_class: "public_browser".into(),
            hour_utc: hour,
            billable: 9,
            diagnostic: 45,
        }],
    };
    p.source.sha256 = source_sha256(&c);
    p.actuals.sha256 = actuals_sha256(&p, &cp, hour);
    let held = HourlyEvidence::Covered(c);
    let restore = login(db, "cp_restore").await;
    let mut sink = CpGapWriter::new(restore.clone());
    let first = restore_gaps(&held, &mut sink, &p, &cp, hour)
        .await
        .expect("9 - 3 - 2");
    assert_eq!(first.len(), 1);
    assert_eq!(
        restore_gaps(&held, &mut sink, &p, &cp, hour).await.unwrap(),
        first
    );
    cp.net.insert(key.clone(), 7);
    assert_eq!(
        restore_gaps(&held, &mut sink, &p, &cp, hour).await,
        Err(GapError::Evidence("actuals_digest"))
    );
    cp.net.insert(key, 2);
    p.actuals.sha256 = actuals_sha256(&p, &cp, hour);
    assert!(
        matches!(restore_gaps(&held,&mut sink,&p,&cp,hour).await,Err(GapError::Dispatch{sqlstate,..}) if sqlstate=="23514")
    );
    assert_eq!(
        count(db, "SELECT count(*) FROM ledger_restore_gap_operation").await,
        1
    );
    let actual: Vec<(Uuid, i64)> =
        sqlx::query_as("SELECT id,units FROM usage_adjustment WHERE reason='restore_gap'")
            .fetch_all(db)
            .await
            .unwrap();
    assert_eq!(actual, [(first[0], 4)]);
    restore.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn prearchive_seal_and_worker_actuals_require_the_same_unbroken_cursor() {
    use metrilark_metering::restore_capture::{CaptureError, capture_gap, recovery_seal};
    let database = Database::new().await;
    let db = &database.admin;
    let mut request = populated_hours(db).await;
    let writer = login(db, "ledger_writer").await;
    let restore = login(db, "cp_restore").await;
    assert!(matches!(
        recovery_seal(&writer).await,
        Err(CaptureError::Unavailable)
    ));
    let cert = ordinary_seal(&writer, request.from_hour).await;
    for pool in [db, &restore] {
        assert!(
            matches!(recovery_seal(pool).await,Err(CaptureError::Sql(e)) if e.as_database_error().and_then(|db|db.code()).as_deref()==Some("42501"))
        );
    }
    assert_eq!(count(db,"SELECT count(*) FROM pg_roles WHERE rolname IN ('ledger_writer','cp_api','cp_readonly','cp_operator_cli','cp_ingest','cp_deletion_runner','cp_collector','cp_failover','cp_restore','cp_janitor','salt_rotator') AND has_function_privilege(rolname,'public.ledger_recovery_seal()','EXECUTE')").await,1);
    let denied = sqlx::query("SELECT ordinary_certificate_id FROM ledger_cursor")
        .execute(&writer)
        .await
        .unwrap_err();
    assert_eq!(
        denied.as_database_error().unwrap().code().as_deref(),
        Some("42501")
    );
    let held = recovery_seal(&writer).await.unwrap();
    assert_eq!(held.certificate_id, cert);
    assert_eq!(held.cursor, (150, 150));
    assert_ne!(held.snapshot_sha256, [0; 32]);
    assert!(capture_gap(&restore, &request, &held).await.is_err());
    let mut changed = held.clone();
    changed.certificate_sha256[0] ^= 1;
    assert!(capture_gap(&writer, &request, &changed).await.is_err());
    execute(
        db,
        "UPDATE public.ledger_cursor SET sealed_until='2026-01-01 12:00:00+00'",
    )
    .await;
    let all = capture_gap(&writer, &request, &held).await.unwrap();
    let first = all.rows.values().next().unwrap();
    assert_eq!((first.sealed, first.late, first.correction), (12, 3, -2));
    assert_eq!(all.rows.len(), 2);
    request.organization_scope = OrganizationScope::One(id(7));
    assert_eq!(
        capture_gap(&writer, &request, &held).await.unwrap().rows,
        all.rows
    );
    request.organization_scope = OrganizationScope::One(id(777));
    assert!(
        capture_gap(&writer, &request, &held)
            .await
            .unwrap()
            .rows
            .is_empty()
    );
    execute(db, "UPDATE public.ledger_cursor SET seq=151").await;
    assert!(capture_gap(&writer, &request, &held).await.is_err());
    execute(db, "UPDATE public.ledger_cursor SET seq=150").await;
    execute(db,"INSERT INTO public.ledger_ordinary_seal_violation(certificate_id,adjustment_id,at) SELECT c.ordinary_certificate_id,a.id,now() FROM public.ledger_cursor c CROSS JOIN public.usage_adjustment a WHERE a.kind='late'").await;
    assert!(matches!(
        recovery_seal(&writer).await,
        Err(CaptureError::Unavailable)
    ));
    assert!(capture_gap(&writer, &request, &held).await.is_err());
    writer.close().await;
    restore.close().await;
}

#[path = "restore_step9_live/held.rs"]
mod held;

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn wrong_owner_is_detected_before_scope_filtering() {
    use metrilark_metering::restore_capture::{CaptureError, capture, capture_gap, recovery_seal};
    let database = Database::new().await;
    let db = &database.admin;
    let mut req = populated_hours(db).await;
    let writer = login(db, "ledger_writer").await;
    ordinary_seal(&writer, req.from_hour).await;
    let seal = recovery_seal(&writer).await.unwrap();
    let allowed:Vec<String>=sqlx::query_scalar("SELECT attname::text FROM pg_attribute WHERE attrelid='public.project'::regclass AND attnum>0 AND NOT attisdropped AND has_column_privilege('ledger_writer',attrelid,attnum,'SELECT') ORDER BY attname").fetch_all(db).await.unwrap();
    assert_eq!(allowed, ["id", "organization_id"]);
    let mut tx = db.begin().await.unwrap();
    let user = Uuid::new_v4();
    sqlx::query("INSERT INTO public.\"user\"(id) VALUES($1)")
        .bind(user)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO organization(id,name,created_by) VALUES($1,'Other',$2)")
        .bind(id(8))
        .bind(user)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO membership(organization_id,user_id,role) VALUES($1,$2,'owner')")
        .bind(id(8))
        .bind(user)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE project SET organization_id=$1 WHERE id=$2")
        .bind(id(8))
        .bind(id(8))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(matches!(
        capture(&writer, &req).await,
        Err(CaptureError::Unavailable)
    ));
    req.organization_scope = OrganizationScope::One(id(8));
    assert!(matches!(
        capture_gap(&writer, &req, &seal).await,
        Err(CaptureError::Unavailable)
    ));
    writer.close().await;
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn waiting_gap_helper_cannot_cross_the_completion_boundary() {
    use metrilark_ops::restore::cp_failover::Failover;
    let database = Database::new().await;
    let db = &database.admin;
    restored_cursor(db).await;
    let cp = Failover::new(login(db, "cp_failover").await);
    let restore = login(db, "cp_restore").await;
    let mut sink = CpGapWriter::new(restore.clone());
    let hour = (Utc::now() - Duration::hours(2))
        .duration_trunc(Duration::hours(1))
        .unwrap();
    let gap = correction(hour);
    let p = proof(hour);
    let document = proof_document(&p, &gap).unwrap();
    cp.pause_for_restore("test").await.unwrap();
    // A real paused run requires the correct captured operation.
    assert_eq!(sqlstate(sink.restore_gap(&gap, &document).await).1, "55000");
    let captured = json!({"operation_id":p.operation_id,"stage":{"kind":"captured","receipt":{
        "receipt_id":p.actuals.id, "envelope":{"sha256":p.actuals.sha256}
    }}});
    sqlx::query("INSERT INTO operator_event(actor_kind,target_type,action,details) VALUES('operator','system','restore.run',$1)")
        .bind(json!({"step":"9","result":captured})).execute(db).await.unwrap();
    // Correct pin reaches the existing certificate check.
    assert_eq!(sqlstate(sink.restore_gap(&gap, &document).await).1, "22023");
    let mut bad = document.clone();
    bad["actuals_sha256"] = json!("ff".repeat(32));
    assert_eq!(sqlstate(sink.restore_gap(&gap, &bad).await).1, "55000");
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&restore)
        .await
        .unwrap();
    let mut tx = db.begin().await.unwrap();
    sqlx::query("SELECT job FROM maintenance_pause WHERE job='all' FOR UPDATE")
        .execute(&mut *tx)
        .await
        .unwrap();
    let close = async {
        let mut waiting = false;
        for _ in 0..100 {
            waiting = sqlx::query_scalar("SELECT pg_backend_pid()=ANY(pg_blocking_pids($1))")
                .bind(pid)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            if waiting {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(waiting);
        sqlx::query("INSERT INTO operator_event(actor_kind,target_type,action,details) VALUES('operator','system','restore.run',$1)")
            .bind(json!({"step":"9","result":{"operation_id":p.operation_id,"stage":{"kind":"applied"}}}))
            .execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    };
    let (result, ()) = tokio::join!(sink.restore_gap(&gap, &document), close);
    assert_eq!(sqlstate(result).1, "55000");
    assert_eq!(
        count(db, "SELECT count(*) FROM ledger_restore_gap_operation").await,
        0
    );
    cp.close().await;
    restore.close().await;
}

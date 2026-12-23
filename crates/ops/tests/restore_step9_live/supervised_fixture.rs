//! The parent independently fixes the status, counts and archive fixture
//! before either service is launched. Only the test parent gets admin access.
use super::*;
use chrono::{DateTime, Utc};
use metrilark_ops::restore::verify::ledger::transport::LiveCheckpoint;
use sqlx::AssertSqlSafe;

pub(super) fn options(database: &str, user: &str, port: u16, password: &str) -> PgConnectOptions {
    PgConnectOptions::new_without_pgpass()
        .host("127.0.0.1")
        .port(port)
        .username(user)
        .database(database)
        .password(&env::var(password).unwrap())
}

pub(super) fn live(seal: &RecoverySeal) -> Operation {
    let (mut op, _) = operation(seal);
    op.target = op.source.frozen_cut.origin;
    op.scope.organization = seed::OrganizationScope::All;
    assert!(op.unchanged_journal().unwrap());
    op
}

pub(super) fn request(op: &Operation) -> HourlyEvidenceRequest {
    HourlyEvidenceRequest {
        operation_id: op.operation_id,
        dataset_id: op.target.dataset_id,
        activation_id: op.target.activation_id,
        epoch: 1,
        organization_scope: OrganizationScope::All,
        from_hour: op.scope.from_hour,
        to_hour: op.scope.to_hour,
    }
}

fn expected(request: &HourlyEvidenceRequest, status: &WindowConsistency) -> HeldSource {
    let WindowConsistency::NotApplicable(na) = status else {
        panic!("live")
    };
    let mut body = SourceSegment {
        kind: SegmentKind::TrueHourly,
        origin: na.active.clone(),
        from_cut: None,
        to_cut: Some(Position {
            txid: 202,
            seq: 202,
        }),
        from_hour: request.from_hour,
        to_hour: request.to_hour,
        rows: [("public_browser", 9), ("trusted_server", 5)]
            .into_iter()
            .map(|(class, n)| HourlyRow {
                organization_id: id(7),
                project_id: id(8),
                env_kind: "production".into(),
                source_class: class.into(),
                hour_utc: request.from_hour,
                billable: n,
                diagnostic: 0,
            })
            .collect(),
        sha256: [0; 32],
    };
    body.sha256 = segment_digest(request, &body);
    HeldSource {
        body: Some(body),
        increments: vec![],
        seed_generations: 0,
    }
}

async fn hold(db: &str, original: &mut Original) {
    original.exposure = None;
    assert!(launch(db, original, "hold", None).await.is_none());
    let path = format!("/vault/{}.exposure", original.slot);
    let pin: ReceiptRef = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(pin.id, id(77));
    original.exposure = Some(pin);
    assert!(launch(db, original, "repeat", None).await.is_none());
}

pub(super) async fn exercise() {
    let database = Database::new().await;
    let admin = &database.admin;
    populated_hours(admin).await;
    let name: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(admin)
        .await
        .unwrap();
    let role_secret = env::var(WRITER_PASSWORD).unwrap();
    assert_eq!(role_secret.len(), 48);
    assert!(role_secret.bytes().all(|v| v.is_ascii_hexdigit()));
    sqlx::raw_sql(AssertSqlSafe(format!(
        "ALTER ROLE ledger_writer PASSWORD '{role_secret}'"
    )))
    .execute(admin)
    .await
    .unwrap();
    let writer = PgPool::connect_with(options(&name, "ledger_writer", 5432, WRITER_PASSWORD))
        .await
        .unwrap();
    let hour: DateTime<Utc> = env::var("PAIR_HOUR").unwrap().parse().unwrap();
    sqlx::query("UPDATE public.ledger_cursor SET sealed_until=$1")
        .bind(hour - Duration::hours(1))
        .execute(admin)
        .await
        .unwrap();
    ordinary_seal(&writer, hour).await;
    let seal = recovery_seal(&writer).await.unwrap();
    assert_eq!(seal.ordinary_until, hour);
    let op = live(&seal);
    let req = request(&op);
    let journal =
        PgPool::connect_with(options("metrilark_journal", "postgres", 5444, "PAIR_ADMIN"))
            .await
            .unwrap();
    let sampler = options(
        "metrilark_journal",
        "budget_sampler",
        5444,
        JOURNAL_PASSWORD,
    );
    let baseline = LiveBaseline::capture(&sampler, op.operation_id, op.target)
        .await
        .unwrap();
    let pin = baseline.receipt_id().unwrap();
    let window = baseline
        .confirm(&sampler, op.operation_id, op.target, pin)
        .await
        .unwrap();
    // Restore only the prefix through event 150. The worker must add
    // events 201 and 202 exactly once after the supervisor saved its pin.
    sqlx::query("INSERT INTO usage_open VALUES($1,$2,'production','public_browser','billable',1,$3,7),($1,$2,'production','trusted_server','billable',1,$3,5)")
        .bind(id(7)).bind(id(9)).bind(hour).execute(admin).await.unwrap();
    let replay = Box::pin(retained::capture(&name, &op)).await;
    let cp = Box::pin(retained::account(&writer, &req)).await;
    Box::pin(replay.reopen(&name, "applied")).await;
    let initial = first_observation(cp, &expected(&req, &window), &window);
    let mut original = Original {
        seal,
        pin,
        scope: initial.scope_pin,
        exposure: None,
        slot: Uuid::new_v4(),
    };
    hold(&name, &mut original).await;
    let (exposure, bytes, reference) = launch(&name, &original, "capture", None).await.unwrap();
    assert_eq!(Some(exposure), original.exposure);
    let reopen = |data: &[u8], key, status, scope, source| {
        LiveCheckpoint::resume(data, key, &op, source, status, scope)
    };
    let exact = reopen(&bytes, reference, pin, original.scope, exposure).unwrap();
    assert_eq!(exact.encode().unwrap(), (bytes.clone(), reference));
    for i in 0..8 {
        let mut data = bytes.clone();
        let mut scope = original.scope;
        let mut key = reference;
        let mut status = pin;
        let mut source = exposure;
        match i {
            0 => data.clear(),
            1 => data[2] ^= 1,
            2 => data.push(b' '),
            3 => key.id = Uuid::new_v4(),
            4 => key.sha256[0] ^= 1,
            5 => scope[0] ^= 1,
            6 => status = Uuid::new_v4(),
            _ => source.sha256[0] ^= 1,
        }
        assert!(reopen(&data, key, status, scope, source).is_err());
    }
    // The test supervisor owns this independent copy. Neither the actor
    // nor either service may supply its replacement on a later launch.
    let audit = PathBuf::from("/tmp").join(format!("{}.checkpoint", original.slot));
    let mut record = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&audit)
        .unwrap();
    record.write_all(&bytes).unwrap();
    record.sync_all().unwrap();
    drop(record);
    drop(bytes);
    let first_slot = original.slot;
    original.slot = Uuid::new_v4();
    hold(&name, &mut original).await;
    sqlx::query("UPDATE journal.quota_usage SET count=count+1 WHERE source_class=2")
        .execute(&journal)
        .await
        .unwrap();
    assert!(launch(&name, &original, "changed", None).await.is_none());
    assert!(launch(&name, &original, "lost", None).await.is_none());
    original.slot = first_slot;
    original.exposure = Some(exposure);
    // The restart must neither recapture the newer journal nor touch CP.
    writer.close().await;
    sqlx::query("ALTER ROLE ledger_writer NOLOGIN")
        .execute(admin)
        .await
        .unwrap();
    // A changed live counter and an unavailable writer cannot replace
    // the original journal slots during subsequent status checks.
    Box::pin(replay.reopen(&name, "reopen")).await;
    for (case, n) in [("advanced", 203_i64), ("regressed", 201), ("restored", 202)] {
        sqlx::query("UPDATE journal.sampler_cursor SET txid=$1::text::xid8,seq=$2")
            .bind(n.to_string())
            .bind(n)
            .execute(&journal)
            .await
            .unwrap();
        Box::pin(replay.reopen(&name, case)).await;
        let saved = (exposure, fs::read(&audit).unwrap(), reference);
        let reply = launch(&name, &original, case, Some(&saved)).await;
        assert_eq!(reply.as_ref(), (case != "regressed").then_some(&saved));
    }
    journal.close().await;
    admin.close().await;
}

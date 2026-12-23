//! A retained cut requests ordinary replay. The worker and the verifier
//! run separately and neither cursor alone proves the hourly totals.
use super::*;
#[path = "process_retained_attempt.rs"]
pub(super) mod attempt;
#[path = "process_retained_commit.rs"]
pub(super) mod commit;
#[path = "process_retained_pins.rs"]
pub(super) mod pins;
#[path = "process_retained_session.rs"]
pub(super) mod session;
#[path = "process_retained_source.rs"]
mod source;
use chrono::{DateTime, Utc};
use metrilark_metering::{CycleOutcome, CyclePools, restore_capture};
use metrilark_ops::restore::verify::{Check, Outcome, Report};
pub(super) use source::reopen;

async fn incomplete(cp: &Failover, since: DateTime<Utc>, journal: &PgPool, caught_up: bool) {
    let attempt = cp.begin_verify(since).await.unwrap();
    assert!(attempt.replay_pending());
    let position = Box::pin(cp.check_retained_replay(&attempt, journal)).await;
    if !caught_up {
        assert!(
            Box::pin(cp.retained_source_pin(&attempt, journal))
                .await
                .is_err()
        );
    }
    if caught_up {
        position.unwrap();
    } else {
        assert!(position.is_err());
    }
    let mut positive =
        Report::new(Check::ALL.map(|c| (c, Outcome::Passed(json!({})))).to_vec()).to_json();
    positive["started_at"] = json!(since);
    assert_eq!(
        cp.record_verify(attempt, &mut positive)
            .await
            .unwrap_err()
            .0,
        "ledger_hourly_evidence_unavailable"
    );
    let mut report = json!({"started_at":since,"verified":false,
        "checks":[{"check":"ledger","outcome":"unavailable"}]});
    let attempt = cp.begin_verify(since).await.unwrap();
    cp.record_verify(attempt, &mut report).await.unwrap();
    assert!(cp.require_verified(since).await.is_err());
    assert!(cp.prepare_release(since).await.is_err());
}

async fn check_hours(
    journal: &PgPool,
    op: &Operation,
    baseline: &seed::LiveBaseline,
    current: &restore_capture::Capture,
    digest: [u8; 32],
) {
    use metrilark_metering::HourCount;
    use metrilark_ops::restore::core::hourly_evidence::{Verify15, hourly_evidence, verify15};
    use metrilark_ops::restore::verify::ledger::transport::read_current_hours;
    let request = &current.request;
    let through = op.source.frozen_cut.position.map(|p| Position {
        txid: p.txid,
        seq: p.seq,
    });
    let options = (*journal.connect_options())
        .clone()
        .username("budget_sampler")
        .password(&env::var(live::PASSWORD).unwrap());
    let pin = op
        .live_window_reference(op.source.frozen_cut)
        .unwrap()
        .unwrap();
    let pool = PgPool::connect_with(options.clone()).await.unwrap();
    let read = async |digest| {
        Box::pin(read_current_hours(
            &pool, baseline, pin, request, through, digest,
        ))
        .await
    };

    let mut bad = digest;
    bad[0] ^= 1;
    assert!(Box::pin(read(bad)).await.is_err());
    let (source, window) = Box::pin(read(digest)).await.unwrap();
    // Alter only a counter in the disposable sampler. The original
    // checksum must still be required even with an unchanged cut.
    let change = async |delta: i64| {
        let n = sqlx::query("UPDATE journal.quota_usage SET count=count+$1")
            .bind(delta)
            .execute(&pool)
            .await
            .unwrap()
            .rows_affected();
        assert_eq!(n, 1);
    };
    change(1).await;
    assert!(matches!(
        Box::pin(read(digest)).await,
        Err(seed::Closed::Conflict)
    ));
    change(-1).await;
    pool.close().await;
    assert_eq!(Box::pin(read(digest)).await.unwrap().0, source);
    let (txid, seq) = current.cut.unwrap();
    let evidence = hourly_evidence(request, Position { txid, seq }, &source);
    let hours = [request.from_hour];
    let mut counts: Vec<_> = current
        .rows
        .iter()
        .map(|(key, totals)| HourCount {
            hour_utc: key.hour,
            organization_id: key.organization,
            project_id: Some(key.project),
            units: totals.open + totals.sealed + totals.late + totals.correction,
        })
        .collect();
    assert_eq!(
        verify15(request, &evidence, &window, &counts, &hours),
        Verify15::Pass
    );
    counts[0].units -= 1;
    assert_eq!(
        verify15(request, &evidence, &window, &counts, &hours),
        Verify15::Mismatch {
            hours: hours.to_vec()
        }
    );
}

async fn changed_history(cp: &Failover, since: DateTime<Utc>, journal: &PgPool) {
    let stale = cp.begin_verify(since).await.unwrap();
    let attempt = cp.begin_verify(since).await.unwrap();
    assert!(
        Box::pin(cp.check_retained_replay(&stale, journal))
            .await
            .is_err()
    );
    Box::pin(cp.check_retained_replay(&attempt, journal))
        .await
        .unwrap();
    // An earlier conflicting row must not be hidden by a correct last row.
    sqlx::query("INSERT INTO journal.ledger_position_history SELECT dataset_id,activation_id,epoch,txid,201,at - interval '1 microsecond' FROM journal.ledger_position WHERE singleton")
        .execute(journal).await.unwrap();
    assert!(
        Box::pin(cp.check_retained_replay(&attempt, journal))
            .await
            .is_err()
    );
    let removed = sqlx::query("DELETE FROM journal.ledger_position_history WHERE seq=201")
        .execute(journal)
        .await
        .unwrap();
    assert_eq!(removed.rows_affected(), 1);
    Box::pin(cp.check_retained_replay(&attempt, journal))
        .await
        .unwrap();
}

// A fresh reservation alone cannot legitimize a changed source, an
// incomplete sequence, or a range borrowed from another operation.
async fn changed_range(
    db: &PgPool,
    cp: &Failover,
    since: DateTime<Utc>,
    journal: &PgPool,
    events: &[(Uuid, Value)],
) {
    for index in 0..4 {
        let (id, original) = &events[index.min(2)];
        let mut bad = original.clone();
        match index {
            0 => bad["result"]["observation"]["volume"] = json!(Uuid::new_v4()),
            1 => bad["step"] = json!("6"),
            2 => bad["result"]["stage"]["from"] = original["result"]["stage"]["through"].clone(),
            _ => bad["result"]["pause"] = json!(Uuid::new_v4()),
        }
        let replace = async |details: &Value| {
            let count = sqlx::query("UPDATE operator_event SET details=$1 WHERE id=$2")
                .bind(details)
                .bind(id)
                .execute(db)
                .await
                .unwrap()
                .rows_affected();
            assert_eq!(count, 1);
        };
        assert_ne!(&bad, original);
        replace(&bad).await;
        let attempt = cp.begin_verify(since).await.unwrap();
        assert!(attempt.replay_pending());
        assert!(
            Box::pin(cp.check_retained_replay(&attempt, journal))
                .await
                .is_err()
        );
        replace(original).await;
    }
}

async fn edit_receipt(db: &PgPool, id: Uuid, value: &Value) {
    let count = sqlx::query("UPDATE operator_event SET details=$1 WHERE id=$2")
        .bind(value)
        .bind(id)
        .execute(db)
        .await
        .unwrap()
        .rows_affected();
    assert_eq!(count, 1);
}

async fn changed_receipt(
    db: &PgPool,
    cp: &Failover,
    journal: &PgPool,
    op: &Operation,
    retained: &source::Saved,
    (id, original): &(Uuid, Value),
) {
    // Both codes are broad and do not identify the tampered field:
    // `ledger_replay_unconfirmed` covers the whole-receipt comparison and
    // many other failures in the retained module, `restore_transition_unconfirmed`
    // any broken audit transition. Detection is proven by the positive
    // control (the untouched receipt pins) followed by a refusal for each
    // field; the codes below only record which of the two paths refused.
    const DIFFERS: &str = "ledger_replay_unconfirmed";
    const CHAIN: &str = "restore_transition_unconfirmed";
    let refused = std::cell::RefCell::new(Vec::new());
    let reject = async |field: &'static str| {
        let code = Box::pin(retained.pin(cp, op, journal))
            .await
            .expect_err(field)
            .0;
        refused.borrow_mut().push((field, code));
    };
    let bounds = &original["result"]["source"];
    assert_eq!(
        bounds["certificate"],
        json!(op.source.ordinary_certificate_id)
    );
    assert_eq!(bounds["from_hour"], json!(op.scope.from_hour));
    // The control: with the untouched receipt the same call confirms the
    // existing row, so each refusal below comes from its one changed field.
    Box::pin(retained.pin(cp, op, journal)).await.unwrap();
    let found: Value = sqlx::query_scalar("SELECT details FROM operator_event WHERE id=$1")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(&found, original);
    for field in ["certificate", "from_hour", "legacy"] {
        let mut bad = original.clone();
        let body = &mut bad["result"];
        match field {
            "certificate" => body["source"][field] = json!(Uuid::new_v4()),
            "from_hour" => body["source"][field] = json!(op.scope.from_hour - Duration::hours(1)),
            _ => {
                body.as_object_mut().unwrap().remove("source").unwrap();
            }
        }
        edit_receipt(db, *id, &bad).await;
        Box::pin(reject(field)).await;
        let found: Value = sqlx::query_scalar("SELECT details FROM operator_event WHERE id=$1")
            .bind(id)
            .fetch_one(db)
            .await
            .unwrap();
        assert_eq!(found, bad);
    }
    for key in ["pause", "operation_id", "opening", "origin", "sha256"] {
        let mut bad = original.clone();
        let value = &mut bad["result"][key];
        if value.is_array() {
            value[0] = json!(value[0].as_u64().unwrap() ^ 1);
        } else {
            *value = json!(Uuid::new_v4());
        }
        edit_receipt(db, *id, &bad).await;
        Box::pin(reject(key)).await;
        if key != "sha256" {
            assert!(Box::pin(cp.gap_status(op.operation_id)).await.is_err());
        }
        let found: Value = sqlx::query_scalar("SELECT details FROM operator_event WHERE id=$1")
            .bind(id)
            .fetch_one(db)
            .await
            .unwrap();
        assert_eq!(found, bad);
    }
    edit_receipt(db, *id, original).await;
    let duplicate:Uuid = sqlx::query_scalar("INSERT INTO operator_event (actor_kind,target_type,action,details) VALUES ('operator','system','restore.run',$1) RETURNING id")
        .bind(original).fetch_one(db).await.unwrap();
    Box::pin(reject("duplicate")).await;
    assert_eq!(
        refused.into_inner(),
        [
            ("certificate", DIFFERS),
            ("from_hour", DIFFERS),
            ("legacy", DIFFERS),
            ("pause", CHAIN),
            ("operation_id", CHAIN),
            ("opening", CHAIN),
            ("origin", CHAIN),
            ("sha256", DIFFERS),
            ("duplicate", CHAIN),
        ]
    );
    assert!(Box::pin(cp.gap_status(op.operation_id)).await.is_err());
    assert_eq!(
        sqlx::query("DELETE FROM operator_event WHERE id=$1")
            .bind(duplicate)
            .execute(db)
            .await
            .unwrap()
            .rows_affected(),
        1
    );
}

async fn lost_receipt(
    db: &PgPool,
    cp: &Failover,
    journal: &PgPool,
    since: DateTime<Utc>,
    (id, original): &(Uuid, Value),
) {
    let old = cp.begin_verify(since).await.unwrap();
    let mut missing = original.clone();
    missing["step"] = json!("6");
    edit_receipt(db, *id, &missing).await;
    assert!(
        Box::pin(cp.retained_source_pin(&old, journal))
            .await
            .is_err()
    );
    let fresh = cp.begin_verify(since).await.unwrap();
    assert!(fresh.replay_pending());
    assert!(
        Box::pin(cp.retained_source_pin(&fresh, journal))
            .await
            .is_err()
    );
    assert!(cp.prepare_release(since).await.is_err());
    edit_receipt(db, *id, original).await;
}

pub(super) async fn exercise(
    db: &PgPool,
    cp: &Failover,
    writer: &PgPool,
    journal: &PgPool,
    op: &Operation,
) {
    let since: DateTime<Utc> = sqlx::query_scalar(
        "SELECT at FROM operator_event WHERE action='restore.run' AND details->>'step'='1' ORDER BY id DESC LIMIT 1"
    ).fetch_one(db).await.unwrap();
    let history = async || {
        sqlx::query_as::<_, (Uuid,Value)>(
            "SELECT id,details FROM operator_event WHERE action='restore.run' AND details->>'step' IN ('7','8','9','9.archive','9.hours','16') ORDER BY id"
        ).fetch_all(db).await.unwrap()
    };
    let before = history().await;
    let [(_, source), (_, unchanged), (_, pending)] = before.as_slice() else {
        panic!("expected steps 7, 8 and 9")
    };
    assert_eq!(source["step"], "7");
    assert_eq!(unchanged["step"], "8");
    assert_eq!(pending["step"], "9");
    for event in [source, unchanged, pending] {
        assert_eq!(event["result"]["operation_id"], json!(op.operation_id));
    }
    let observation = &source["result"]["observation"];
    let stage = &pending["result"]["stage"];
    assert_eq!(stage["kind"], "replay_pending");
    assert_eq!(stage["from"], json!(op.source.cp_cursor));
    assert_eq!(stage["through"], json!(op.source.frozen_cut));
    assert_eq!(stage["from"], observation["cursor"]);
    assert_eq!(stage["through"], observation["replay_through"]);
    assert!(observation["gap"].is_null());
    if env::var(live::CASE).as_deref() != Ok("retained") {
        Box::pin(incomplete(cp, since, journal, false)).await;
        assert_eq!(history().await, before);
        return;
    }

    let mut request = crate::hours_request();
    request.operation_id = op.operation_id;
    request.from_hour = op.scope.from_hour;
    request.to_hour = op.scope.to_hour;
    let capture = async || restore_capture::capture(writer, &request).await.unwrap();
    let mirror = async || {
        sqlx::query_as::<_,(i64,i64,i64)>(
        "SELECT txid::text::bigint,seq,(SELECT count(*) FROM journal.ledger_position_history) FROM journal.ledger_position WHERE singleton"
    ).fetch_one(journal).await.unwrap()
    };
    let sampler = (*journal.connect_options())
        .clone()
        .username("budget_sampler")
        .password(&env::var(live::PASSWORD).unwrap());
    let baseline = seed::LiveBaseline::capture(&sampler, op.operation_id, op.target)
        .await
        .unwrap();
    assert!(baseline.first_generation_at(op.source.frozen_cut));
    let pause: Uuid = serde_json::from_value(pending["result"]["pause"].clone()).unwrap();
    let retained = Box::pin(source::save(
        op, pause, writer, journal, &baseline, &request,
    ))
    .await;
    let markers = async || {
        sqlx::query_as::<_, (Uuid,Value)>(
            "SELECT id,details FROM operator_event WHERE action='restore.run' AND details->>'step'='9.retained' ORDER BY id"
        ).fetch_all(db).await.unwrap()
    };
    assert!(markers().await.is_empty());
    if commit::installed() {
        Box::pin(commit::installation(db, cp, op, journal, pause)).await;
    } else if retained.local_root().is_none() {
        for case in [
            "wrong-account",
            "wrong-process",
            "different-operation",
            "disconnect",
            "missing",
            "changed",
            "failed-exit",
        ] {
            assert!(
                Box::pin(commit::remote(cp, op, journal, case))
                    .await
                    .is_err()
            );
            assert!(markers().await.is_empty());
        }
    }
    let audit_link = session::Link::open().await;
    if audit_link.is_some() {
        let root = std::path::Path::new("/held/retained");
        let files = commit::inventory(root, op);
        for phase in [
            "second",
            "trailer",
            "replay",
            "exit",
            "volume",
            "registration",
        ] {
            fs::write("audit-fault", phase).unwrap();
            Box::pin(commit::run(db, journal, op, retained.local_root(), false)).await;
            assert_eq!(files, commit::inventory(root, op));
            assert!(markers().await.is_empty());
            assert_eq!(history().await, before);
        }
    }
    Box::pin(commit::run(db, journal, op, retained.local_root(), true)).await;
    let saved = markers().await;
    assert_eq!(saved.len(), 1);
    Box::pin(cp.gap_status(op.operation_id)).await.unwrap();
    Box::pin(changed_receipt(db, cp, journal, op, &retained, &saved[0])).await;
    Box::pin(commit::run(db, journal, op, retained.local_root(), false)).await;
    if let Some(link) = audit_link {
        link.close().await;
        writeln!(
            std::io::stdout().lock(),
            "retained remote audit rollback passed"
        )
        .unwrap();
    }
    assert_eq!(markers().await, saved);
    Box::pin(incomplete(cp, since, journal, false)).await;
    assert!(Box::pin(retained.pin(cp, op, journal)).await.is_err());
    assert_eq!(history().await, before);
    let initial = capture().await;
    assert_eq!(initial.cut, Some((150, 150)));
    assert_eq!(mirror().await, (150, 150, 0));
    assert_eq!(initial.rows.len(), 1);
    let (key, units) = initial.rows.first_key_value().unwrap();
    assert_eq!(
        (key.organization, key.project, key.hour),
        (id(7), id(8), request.from_hour)
    );
    assert_eq!(units.open, 3);

    // Keep the mirror write blocked past the test connection's lock
    // timeout. The control-plane commit has already completed by then.
    let mut held = journal.begin().await.unwrap();
    sqlx::query("SELECT seq FROM journal.ledger_position WHERE singleton FOR UPDATE")
        .fetch_one(&mut *held)
        .await
        .unwrap();
    let reader = if env::var("PAIR_FIXTURE").as_deref() == Ok("linux-retained-v1") {
        env::var("PAIR_LEDGER_JOURNAL").unwrap()
    } else {
        env::var(live::PASSWORD).unwrap()
    };
    let worker = || async {
        let options = (*journal.connect_options())
            .clone()
            .username("ledger_journal")
            .password(&reader)
            .options([("lock_timeout", "300ms")]);
        CyclePools {
            control: writer.clone(),
            journal: PgPool::connect_with(options).await.unwrap(),
        }
    };
    let first = worker().await;
    assert_eq!(
        Box::pin(first.run_once()).await.unwrap(),
        CycleOutcome::Applied
    );
    first.journal.close().await;
    held.rollback().await.unwrap();
    let applied = capture().await;
    assert_eq!(applied.cut, Some((202, 202)));
    let mut expected = initial.rows.clone();
    expected.get_mut(key).unwrap().open += 2;
    assert_eq!(applied.rows, expected);
    assert_eq!(mirror().await, (150, 150, 0));
    Box::pin(incomplete(cp, since, journal, false)).await;
    for n in 1..=2 {
        let retry = worker().await;
        assert_eq!(
            Box::pin(retry.run_once()).await.unwrap(),
            CycleOutcome::CaughtUp
        );
        retry.journal.close().await;
        let next = capture().await;
        assert_eq!(next.cut, applied.cut);
        assert_eq!(next.digest, applied.digest);
        assert_eq!(next.rows, expected);
        assert_eq!(mirror().await, (202, 202, n));
    }
    Box::pin(changed_history(cp, since, journal)).await;
    Box::pin(changed_range(db, cp, since, journal, &before)).await;
    Box::pin(lost_receipt(db, cp, journal, since, &saved[0])).await;
    let attempt = cp.begin_verify(since).await.unwrap();
    let pin = Box::pin(cp.retained_source_pin(&attempt, journal))
        .await
        .unwrap();
    assert_eq!(markers().await, saved);
    let prior_mirror = mirror().await;
    let digest = Box::pin(retained.restart(op, journal, pin)).await;
    Box::pin(attempt::verify(db, cp, journal, since, digest, &saved[0])).await;
    assert_eq!(markers().await, saved);
    assert_eq!(mirror().await, prior_mirror);
    let unchanged = capture().await;
    assert_eq!(unchanged.cut, applied.cut);
    assert_eq!(unchanged.rows, applied.rows);
    assert_eq!(unchanged.digest, applied.digest);
    Box::pin(check_hours(journal, op, &baseline, &applied, digest)).await;
    Box::pin(incomplete(cp, since, journal, true)).await;
    no_corrections(db).await;
    assert_eq!(history().await, before);
    writeln!(
        std::io::stdout().lock(),
        "retained cut and worker retry passed"
    )
    .unwrap();
}

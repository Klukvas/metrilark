//! Run the real control-plane transitions after the last remote read.
//! Keep the tamper tests separate from the installed verification command.
use super::*;
use crate::{PgConnectOptions, PgPoolOptions};
use metrilark_ops::restore::cp_failover::RestoreMode;

#[path = "archive_analytics.rs"]
mod analytics;
#[path = "archive_worker_pair.rs"]
mod pair;
#[path = "archive_replay.rs"]
mod replay;
#[path = "archive_worker.rs"]
mod worker;

pub(super) async fn exercise(admin: &PgPool, name: &str, password: &str, port: u16) {
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(
            PgConnectOptions::new_without_pgpass()
                .host("127.0.0.1")
                .port(5432)
                .database(name)
                .username("cp_failover")
                .password(password),
        )
        .await
        .unwrap();
    let cp = Failover::new(pool);
    let since:chrono::DateTime<chrono::Utc>=sqlx::query_scalar(
        "SELECT at FROM operator_event WHERE action='restore.run' AND details->>'step'='1' ORDER BY id DESC LIMIT 1"
    ).fetch_one(admin).await.unwrap();
    let refused = async || {
        assert!(cp.begin_verify(since).await.is_err());
        assert!(cp.require_verified(since).await.is_err());
    };
    refused().await;
    let journal = crate::archive_run::journal_pair().await;
    assert!(
        Box::pin(cp.check_unchanged_journal(id(76), since, &journal))
            .await
            .is_err()
    );
    assert!(cp.release_billing(0).await.unwrap().reconciled);
    refused().await;
    Box::pin(pair::exercise(&cp, admin, since, &journal, port)).await;
    Box::pin(worker::exercise(&cp, admin, since, &journal)).await;
    cp.open_cabinet(RestoreMode::Promote, since).await.unwrap();
    let fresh = crate::archive_run::journal_pair().await;
    assert!(
        Box::pin(cp.check_unchanged_journal(id(76), since, &fresh))
            .await
            .is_err()
    );
    fresh.close().await;
    refused().await;
    analytics::prepare(admin, name, password).await;
    if env::var("METRILARK_TEST_RESTORE_PATH").as_deref() == Ok("ordered") {
        Box::pin(analytics::checkpoint::exercise(
            admin, &cp, since, name, true,
        ))
        .await;
        Box::pin(analytics::exercise(admin, &cp, since, name)).await;
        Box::pin(analytics::verify(admin, &cp, since, name, port)).await;
        analytics::cleanup();
        cp.close().await;
        return;
    }
    for phase in ["before_replay", "after_replay"] {
        let mut result = replay::report(phase, "copy-a", since);
        let pending = replay::pending(&result);
        let mut failure = pending.clone();
        failure["code"] = json!("offline");
        failure["sub_steps"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"registry","status":"failed","code":"offline"}));
        let mut diagnostic = failure.clone();
        diagnostic["sub_steps"] = json!([{"name":"copy","status":"failed","code":"offline"}]);
        if phase == "before_replay" {
            diagnostic["phase"] = json!("before_replay_preflight");
        }
        cp.record_step("12", diagnostic).await.unwrap();
        cp.begin_mutation("12", pending.clone())
            .await
            .unwrap()
            .finish(failure)
            .await
            .unwrap();
        refused().await;
        let guard = cp.begin_mutation("12", pending.clone()).await.unwrap();
        guard.finish_report(&mut result).await.unwrap();
        let latest:Value=sqlx::query_scalar("SELECT details->'result' FROM operator_event WHERE action='restore.run' ORDER BY id DESC LIMIT 1")
            .fetch_one(admin).await.unwrap();
        assert_eq!(result, latest);
        refused().await;
    }
    Box::pin(analytics::exercise(admin, &cp, since, name)).await;
    let before = async || {
        sqlx::query_as::<_,(Uuid,Value)>(
        "SELECT id,details FROM operator_event WHERE action='restore.run' AND details->>'step' IN ('10','11a','12','13','14') ORDER BY id"
    ).fetch_all(admin).await.unwrap()
    };
    let original = before().await;
    // 10, 11a, then five rows per phase and per step. Each five
    // contains a diagnostic or interruption, a failure pair and a retry.
    assert_eq!(original.len(), 22);
    let change = async |index: usize, data: &Value| {
        let result = sqlx::query("UPDATE operator_event SET details=$1 WHERE id=$2")
            .bind(data)
            .bind(original[index].0)
            .execute(admin)
            .await
            .unwrap();
        assert_eq!(result.rows_affected(), 1);
    };
    let restore = async |index: usize| change(index, &original[index].1).await;
    // Both attempts in phase two agree with one another but differ from phase one.
    for (i, (_, entry)) in original.iter().enumerate().take(12).skip(8) {
        let mut bad = entry.clone();
        bad["result"]["sub_steps"][0]["details"]["checkpoint_sha256"] = json!("12".repeat(32));
        change(i, &bad).await;
    }
    refused().await;
    for i in 8..12 {
        restore(i).await;
    }
    let mut short = original[11].1.clone();
    short["result"]["sub_steps"].as_array_mut().unwrap().pop();
    change(11, &short).await;
    refused().await;
    restore(11).await;
    let pending = cp.begin_verify(since).await.unwrap();
    let mut report = json!({"started_at":since,"verified":false,"checks":[{"check":"ledger","outcome":"unavailable"}]});
    let mut altered = original[16].1.clone();
    altered["result"]["done"]["projects"] = json!(40);
    change(16, &altered).await;
    assert!(cp.record_verify(pending, &mut report).await.is_err());
    restore(16).await;
    for (index, (_, details)) in original.iter().enumerate() {
        let mut hidden = details.clone();
        hidden["step"] = json!("fixture-hidden");
        change(index, &hidden).await;
        refused().await;
        restore(index).await;
    }
    // A whole valid pair out of order must fail independently of its ids.
    for index in 0..2 {
        change(5 + index, &original[10 + index].1).await;
        change(10 + index, &original[5 + index].1).await;
    }
    refused().await;
    for i in [5, 6, 10, 11] {
        restore(i).await;
    }
    for (i, key, wrong) in [
        (0, "reconciled", json!(false)),
        (1, "mode", json!("invalid")),
        (2, "sub_steps", json!([])),
        (2, "backup_id", json!("copy-b")),
        (4, "attempt", json!(Uuid::new_v4())),
        (6, "attempt", json!(Uuid::new_v4())),
        (7, "pending", json!(false)),
        (7, "code", json!("changed")),
        (8, "backup_id", json!("copy-b")),
        (14, "code", Value::Null),
        (16, "complete", json!(false)),
        (16, "done", Value::Null),
        (
            16,
            "done",
            json!({"projects":2,"updated":5,"staging_floor":"unknown"}),
        ),
        (
            16,
            "done",
            json!({"projects":2,"updated":3,"staging_floor":"known"}),
        ),
        (16, "code", json!("offline")),
        (21, "code", json!("offline")),
        (17, "reason", json!("restore_backup_older_than_replay")),
        (18, "from", json!("2026-12-11T00:00:01Z")),
        (19, "attempt", json!(Uuid::new_v4())),
        (19, "code", Value::Null),
        (20, "to", json!("2026-12-11T04:00:00Z")),
        (20, "attempt", original[17].1["result"]["attempt"].clone()),
        (21, "pending", json!(true)),
    ] {
        let mut bad = original[i].1.clone();
        bad["result"][key] = wrong;
        change(i, &bad).await;
        refused().await;
        restore(i).await;
    }
    let interrupted:Uuid=sqlx::query_scalar(
        "INSERT INTO operator_event(actor_kind,target_type,action,details) VALUES('operator','system','failover.run',$1) RETURNING id"
    ).bind(json!({"step":"11","operation":Uuid::new_v4(),"result":{}})).fetch_one(admin).await.unwrap();
    refused().await;
    sqlx::query("DELETE FROM operator_event WHERE id=$1")
        .bind(interrupted)
        .execute(admin)
        .await
        .unwrap();
    assert_eq!(before().await, original);
    // Even before verification starts, changes to the earlier cut or
    // worker reply must fail. A digest over only the newest rows is insufficient.
    let early:Vec<(Uuid,Value)>=sqlx::query_as("SELECT id,details FROM operator_event WHERE action='restore.run' AND details->>'step' IN ('9','9.hours') ORDER BY id").fetch_all(admin).await.unwrap();
    assert_eq!(early.len(), 6);
    for (index, (id, details)) in early.iter().enumerate() {
        let mut bad = details.clone();
        match index {
            0 => bad["result"]["stage"]["live"]["operation_id"] = json!(Uuid::new_v4()),
            1 => bad["result"]["stage"]["inserted"] = json!(100009),
            2 => bad["result"]["stage"]["receipt"]["receipt_id"] = json!(Uuid::new_v4()),
            3 => bad["result"]["stage"]["adjustments"] = json!(100007),
            4 => bad["result"]["prior"] = json!(vec![98u8; 32]),
            _ => bad["result"]["checkpoint"] = json!("{}"),
        }
        let write = async |v: &Value| {
            assert_eq!(
                sqlx::query("UPDATE operator_event SET details=$1 WHERE id=$2")
                    .bind(v)
                    .bind(id)
                    .execute(admin)
                    .await
                    .unwrap()
                    .rows_affected(),
                1
            );
        };
        write(&bad).await;
        refused().await;
        write(details).await;
    }
    // Removing the entire hourly group cannot select an older workflow.
    let hidden:Vec<(Uuid,Value)>=sqlx::query_as("SELECT id,details FROM operator_event WHERE action='restore.run' AND details->>'step' IN ('9.archive','9.hours')").fetch_all(admin).await.unwrap();
    assert_eq!(hidden.len(), 3);
    for (id, _) in &hidden {
        sqlx::query("UPDATE operator_event SET details=$1 WHERE id=$2")
            .bind(json!({"step":"fixture-hidden"}))
            .bind(id)
            .execute(admin)
            .await
            .unwrap();
    }
    refused().await;
    for (id, details) in hidden {
        sqlx::query("UPDATE operator_event SET details=$1 WHERE id=$2")
            .bind(details)
            .bind(id)
            .execute(admin)
            .await
            .unwrap();
    }
    // A changed CP position is invisible in operator_event. Re-read it
    // both before reserving verification and immediately before commit.
    let advance = async || {
        assert_eq!(
            sqlx::query("UPDATE public.ledger_cursor SET seq=seq+1 WHERE epoch=1")
                .execute(admin)
                .await
                .unwrap()
                .rows_affected(),
            1
        );
    };
    let rewind = async || {
        assert_eq!(
            sqlx::query("UPDATE public.ledger_cursor SET seq=seq-1 WHERE epoch=1")
                .execute(admin)
                .await
                .unwrap()
                .rows_affected(),
            1
        );
    };
    advance().await;
    refused().await;
    rewind().await;
    let check = cp.begin_verify(since).await.unwrap();
    advance().await;
    assert!(cp.record_verify(check, &mut report).await.is_err());
    rewind().await;
    let check = cp.begin_verify(since).await.unwrap();
    let mut positive = json!({"started_at":since,"verified":true,"checks":[{"check":"ledger","outcome":"passed"}]});
    assert!(cp.record_verify(check, &mut positive).await.is_err());
    let check = cp.begin_verify(since).await.unwrap();
    cp.record_verify(check, &mut report).await.unwrap();
    // A retry must enforce the same ledger restrictions on earlier
    // reports as the original writer, even with a negative overall result.
    let (key,valid)=sqlx::query_as::<_,(Uuid,Value)>("SELECT id,details FROM operator_event WHERE action='restore.run' AND details->>'step'='15' ORDER BY id DESC LIMIT 1").fetch_one(admin).await.unwrap();
    let replace = async |d: &Value| {
        let changed = sqlx::query("UPDATE operator_event SET details=$1 WHERE id=$2")
            .bind(d)
            .bind(key)
            .execute(admin)
            .await
            .unwrap();
        assert_eq!(changed.rows_affected(), 1);
    };
    for checks in [json!([{"check":"ledger","outcome":"passed"}]), Value::Null] {
        let mut bad = valid.clone();
        bad["result"]["checks"] = checks;
        replace(&bad).await;
        assert!(
            cp.begin_verify(since).await.is_err(),
            "invalid previous ledger report accepted"
        );
        replace(&valid).await;
    }
    // A plausible all-green tail must not bypass the registered history
    // when step 16 runs in a fresh process. Never commit the release here.
    let mut fake = valid.clone();
    fake["result"]["verified"] = json!(true);
    fake["result"]["checks"] = Value::Array(
        metrilark_ops::restore::verify::Check::ALL
            .iter()
            .map(|c| json!({"check":c.as_str(),"outcome":"passed"}))
            .collect(),
    );
    replace(&fake).await;
    assert!(cp.require_verified(since).await.is_err());
    assert!(cp.prepare_release(since).await.is_err());
    replace(&valid).await;
    let retry = Box::pin(pair::after_replay(&cp, admin, since, port)).await;
    cp.record_verify(retry, &mut report).await.unwrap();
    assert!(cp.require_verified(since).await.is_err());
    assert!(cp.release(since, false).await.is_err());
    Box::pin(analytics::checkpoint::exercise(
        admin, &cp, since, name, false,
    ))
    .await;
    analytics::cleanup();
    cp.close().await;
}

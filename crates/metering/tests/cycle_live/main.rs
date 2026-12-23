//! E3 live checks for 3-03 S3 ledger cycle (journal-pg + control plane).
//!
//! Driven by `scripts/ci/journal_ledger.py` with
//! `METRILARK_LEDGER_CYCLE_*` (disposable journal + owned CP). Fail-closed:
//! selecting these ignored tests without the env panics (no silent skip).
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod bootstrap;
mod fixture;

use chrono::{Duration, TimeZone, Timelike, Utc};
use fixture::{
    FIXTURE_ENVIRONMENT, FIXTURE_ORG, FIXTURE_PROJECT, assert_ledger_position_bottom,
    connect_control, connect_journal, control_pool, control_pool_far_from_utc,
    ensure_event_day_partition, insert_event, insert_stale_mirror_history, journal_pool,
    ledger_cursor_position, meta_origin, mirror_history_count, mirror_position,
    require_ledger_cycle_env, reset_ledger_cursor, seed_control_tenant, set_journal_head,
    usage_late_units, usage_ledger_units, usage_open_units,
};
use metrilark_metering::{
    CycleError, CycleOutcome, CyclePools, EVENT_BATCH_LIMIT, HourCount, HourlyError,
    HourlyEvidenceRequest, OrganizationScope, ReconcileJob, WindowCloseInput, aged_rows_present,
    expire_overdue_threshold, fetch_hourly_evidence, insert_window_close, last_hour_of_window,
    run_expire_step, snapshot_closed_windows_after_seal, window_end_exclusive,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

async fn pools() -> CyclePools {
    CyclePools {
        journal: journal_pool("ledger_journal").await,
        control: control_pool("ledger_writer").await,
    }
}

async fn catch_up(pools: &CyclePools) -> Vec<CycleOutcome> {
    let mut outcomes = Vec::new();
    for _ in 0..64 {
        let outcome = pools.run_once().await.expect("run_once");
        outcomes.push(outcome);
        match outcome {
            CycleOutcome::CaughtUp => break,
            CycleOutcome::Idle => break,
            CycleOutcome::Applied => {}
        }
    }
    outcomes
}

/// Keep `processed_until` on the event timestamp so the event's hour stays open
/// (P − 1h floors to the previous hour; sealing would move rows into usage_ledger).
async fn publish_head(
    journal_admin: &mut sqlx::PgConnection,
    txid: u64,
    seq: i64,
    accepted_at: chrono::DateTime<Utc>,
) {
    set_journal_head(journal_admin, txid, seq, accepted_at, accepted_at).await;
}

async fn accounted_units(control_admin: &mut sqlx::PgConnection) -> i64 {
    // Catch-up may seal a straddling older hour into usage_ledger in the same cycle.
    usage_open_units(control_admin).await
        + usage_late_units(control_admin).await
        + usage_ledger_units(control_admin).await
}

async fn prepare_bases() -> (
    sqlx::PgConnection,
    sqlx::PgConnection,
    uuid::Uuid,
    uuid::Uuid,
    i32,
) {
    require_ledger_cycle_env();
    let mut journal_admin = connect_journal("postgres").await;
    let mut control_admin = connect_control("postgres").await;
    let day = Utc::now().date_naive();
    ensure_event_day_partition(&mut journal_admin, day).await;
    ensure_event_day_partition(&mut journal_admin, day - chrono::Duration::days(1)).await;
    seed_control_tenant(&mut control_admin).await;
    // Product bootstrap path (no fixture INSERT into ledger_position).
    assert_ledger_position_bottom(&mut journal_admin).await;
    let (dataset_id, activation_id, epoch) = meta_origin(&mut journal_admin).await;
    (
        journal_admin,
        control_admin,
        dataset_id,
        activation_id,
        epoch,
    )
}

#[tokio::test]
#[ignore = "needs METRILARK_LEDGER_CYCLE_*; journal-schema via journal_ledger.py"]
async fn lag_after_cp_downtime_catches_full_tail() {
    let (mut journal_admin, mut control_admin, dataset_id, activation_id, epoch) =
        prepare_bases().await;
    // Pin inside one UTC hour so catch-up sealing is not confused with the
    // lagged-tail assertion (wall-clock near :00 straddles hours).
    let now = Utc::now();
    let hour = now
        .date_naive()
        .and_hms_opt(now.hour().max(1), 30, 0)
        .unwrap()
        .and_utc();
    let old = hour - Duration::minutes(10);

    // C parked on an old row; journal then advances ~10 min (CP was down).
    let (txid_c, seq_c) = insert_event(&mut journal_admin, "lag-c", old, 1, 1).await;
    let mut last = (txid_c, seq_c, old);
    for i in 1..=5 {
        let at = old + Duration::minutes(i as i64 * 2);
        let (txid, seq) = insert_event(&mut journal_admin, &format!("lag-{i}"), at, 1, 1).await;
        last = (txid, seq, at);
    }
    publish_head(&mut journal_admin, last.0, last.1, last.2).await;
    reset_ledger_cursor(
        &mut control_admin,
        dataset_id,
        activation_id,
        epoch,
        Some((txid_c, seq_c)),
        None,
    )
    .await;

    let pools = pools().await;
    let outcomes = catch_up(&pools).await;
    assert!(
        outcomes.iter().any(|o| matches!(o, CycleOutcome::Applied)),
        "expected Applied while catching 10-min lag (Idle-only means J-based time filter bug): {outcomes:?}"
    );
    assert_eq!(
        accounted_units(&mut control_admin).await,
        5,
        "usage must include the full lagged tail after C"
    );
    let (txid, seq, _) = ledger_cursor_position(&mut control_admin).await;
    assert_eq!(txid, Some(last.0 as i64));
    assert_eq!(seq, Some(last.1));
    let (mirror_txid, mirror_seq) = mirror_position(&mut journal_admin).await;
    assert_eq!(mirror_txid.as_deref(), Some(last.0.to_string().as_str()));
    assert_eq!(mirror_seq, Some(last.1));
}

#[tokio::test]
#[ignore = "needs METRILARK_LEDGER_CYCLE_*; journal-schema via journal_ledger.py"]
async fn batch_over_limit_matches_single_pass_total() {
    let (mut journal_admin, mut control_admin, dataset_id, activation_id, epoch) =
        prepare_bases().await;
    let now = Utc::now().with_nanosecond(0).unwrap();
    let count = (EVENT_BATCH_LIMIT as usize) + 4;
    let mut last = None;
    for i in 0..count {
        let at = now - Duration::seconds((count - i) as i64);
        let (txid, seq) = insert_event(&mut journal_admin, &format!("bat-{i}"), at, 1, 1).await;
        last = Some((txid, seq, at));
    }
    let (txid_j, seq_j, at_j) = last.expect("events");
    publish_head(&mut journal_admin, txid_j, seq_j, at_j).await;
    reset_ledger_cursor(
        &mut control_admin,
        dataset_id,
        activation_id,
        epoch,
        None,
        None,
    )
    .await;
    let pools = pools().await;
    let outcomes = catch_up(&pools).await;
    let applied = outcomes
        .iter()
        .filter(|o| matches!(o, CycleOutcome::Applied))
        .count();
    assert!(
        applied >= 2,
        ">{EVENT_BATCH_LIMIT} rows must take multiple cycles: {outcomes:?}"
    );
    assert_eq!(accounted_units(&mut control_admin).await, count as i64);
    let (txid, seq, _) = ledger_cursor_position(&mut control_admin).await;
    assert_eq!(txid, Some(txid_j as i64));
    assert_eq!(seq, Some(seq_j));
}

#[tokio::test]
#[ignore = "needs METRILARK_LEDGER_CYCLE_*; journal-schema via journal_ledger.py"]
async fn replay_of_same_tail_does_not_change_usage() {
    let (mut journal_admin, mut control_admin, dataset_id, activation_id, epoch) =
        prepare_bases().await;
    let now = Utc::now();
    let mut last = None;
    for i in 0..3 {
        let at = now - Duration::seconds(3 - i);
        let (txid, seq) = insert_event(&mut journal_admin, &format!("rep-{i}"), at, 1, 1).await;
        last = Some((txid, seq, at));
    }
    let (txid_j, seq_j, at_j) = last.expect("events");
    publish_head(&mut journal_admin, txid_j, seq_j, at_j).await;
    reset_ledger_cursor(
        &mut control_admin,
        dataset_id,
        activation_id,
        epoch,
        None,
        None,
    )
    .await;
    let pools = pools().await;
    catch_up(&pools).await;
    let units = accounted_units(&mut control_admin).await;
    assert_eq!(units, 3);
    // Replay after COMMIT (cursor already at J): no double count.
    let again = catch_up(&pools).await;
    assert!(
        again
            .iter()
            .all(|o| matches!(o, CycleOutcome::CaughtUp | CycleOutcome::Idle)),
        "{again:?}"
    );
    assert_eq!(accounted_units(&mut control_admin).await, units);
    // Simulate crash after COMMIT before mirror: reset only mirror and re-run —
    // usage must stay put because CP cursor did not rewind.
    sqlx::query("UPDATE journal.ledger_position SET txid=NULL, seq=NULL, at=now() WHERE singleton")
        .execute(&mut journal_admin)
        .await
        .expect("clear mirror");
    let _ = pools.run_once().await.expect("replay after mirror loss");
    assert_eq!(accounted_units(&mut control_admin).await, units);
}

#[tokio::test]
#[ignore = "needs METRILARK_LEDGER_CYCLE_*; journal-schema via journal_ledger.py"]
async fn foreign_epoch_stops_without_cp_dml() {
    let (mut journal_admin, mut control_admin, dataset_id, activation_id, epoch) =
        prepare_bases().await;
    let now = Utc::now();
    let (txid, seq) = insert_event(&mut journal_admin, "epoch-1", now, 1, 1).await;
    publish_head(&mut journal_admin, txid, seq, now).await;
    reset_ledger_cursor(
        &mut control_admin,
        dataset_id,
        activation_id,
        epoch + 1,
        None,
        None,
    )
    .await;
    let pools = pools().await;
    let err = pools.run_once().await.expect_err("foreign epoch");
    assert!(
        matches!(err, CycleError::EpochMismatch),
        "expected EpochMismatch, got {err:?}"
    );
    assert_eq!(usage_open_units(&mut control_admin).await, 0);
    let (txid_c, seq_c, epoch_c) = ledger_cursor_position(&mut control_admin).await;
    assert_eq!(txid_c, None);
    assert_eq!(seq_c, None);
    assert_eq!(epoch_c, epoch + 1);
}

#[tokio::test]
#[ignore = "needs METRILARK_LEDGER_CYCLE_*; journal-schema via journal_ledger.py"]
async fn late_row_into_sealed_hour_writes_adjustment() {
    let (mut journal_admin, mut control_admin, dataset_id, activation_id, epoch) =
        prepare_bases().await;
    let sealed_hour = (Utc::now() - Duration::hours(3))
        .with_minute(0)
        .unwrap()
        .with_second(0)
        .unwrap()
        .with_nanosecond(0)
        .unwrap();
    let accepted = sealed_hour + Duration::minutes(15);
    let (txid, seq) = insert_event(&mut journal_admin, "late-1", accepted, 1, 1).await;
    // P far ahead so the sealed hour stays sealed for classification.
    set_journal_head(
        &mut journal_admin,
        txid,
        seq,
        accepted,
        accepted + Duration::hours(2),
    )
    .await;
    reset_ledger_cursor(
        &mut control_admin,
        dataset_id,
        activation_id,
        epoch,
        None,
        Some(sealed_hour),
    )
    .await;
    let pools = pools().await;
    catch_up(&pools).await;
    assert_eq!(usage_late_units(&mut control_admin).await, 1);
    assert_eq!(usage_open_units(&mut control_admin).await, 0);
    let _ = FIXTURE_ORG;
    let _ = FIXTURE_ENVIRONMENT;
}

#[tokio::test]
#[ignore = "needs METRILARK_LEDGER_CYCLE_*; journal-schema via journal_ledger.py"]
async fn mirror_writes_only_after_commit_and_purges_old_history() {
    let (mut journal_admin, mut control_admin, dataset_id, activation_id, epoch) =
        prepare_bases().await;
    insert_stale_mirror_history(
        &mut journal_admin,
        dataset_id,
        activation_id,
        epoch,
        Duration::hours(2),
    )
    .await;
    let stale_before = mirror_history_count(&mut journal_admin).await;
    assert!(stale_before >= 1);

    let now = Utc::now();
    let (txid, seq) = insert_event(&mut journal_admin, "mir-1", now, 1, 1).await;
    publish_head(&mut journal_admin, txid, seq, now).await;
    reset_ledger_cursor(
        &mut control_admin,
        dataset_id,
        activation_id,
        epoch,
        None,
        None,
    )
    .await;
    let pools = pools().await;
    let outcome = pools.run_once().await.expect("apply");
    assert_eq!(outcome, CycleOutcome::Applied);
    let (mirror_txid, mirror_seq) = mirror_position(&mut journal_admin).await;
    assert_eq!(mirror_txid.as_deref(), Some(txid.to_string().as_str()));
    assert_eq!(mirror_seq, Some(seq));
    let old_left: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM journal.ledger_position_history \
         WHERE at < now() - interval '1 hour'",
    )
    .fetch_one(&mut journal_admin)
    .await
    .expect("old history");
    assert_eq!(old_left, 0, "mirror purge must drop history older than 1h");
    assert!(mirror_history_count(&mut journal_admin).await >= 1);
}

#[tokio::test]
#[ignore = "needs METRILARK_LEDGER_CYCLE_*; journal-schema via journal_ledger.py"]
async fn window_close_insert_path() {
    // E5: live /*cp:quota_window_close_insert*/ via insert_window_close (not raw SQL).
    require_ledger_cycle_env();
    let mut control_admin = connect_control("postgres").await;
    seed_control_tenant(&mut control_admin).await;
    let plan = "ci-window-close-e5-live";
    let plan_exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM plan WHERE id=$1)")
        .bind(plan)
        .fetch_one(&mut control_admin)
        .await
        .expect("plan exists");
    if !plan_exists {
        sqlx::query(
            "INSERT INTO plan(id,name,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,self_serve) \
             VALUES ($1,'CI window close live',1000,120,150,200,100,false)",
        )
        .bind(plan)
        .execute(&mut control_admin)
        .await
        .expect("insert plan");
    }
    let start = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let end = Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap();
    sqlx::query("DELETE FROM quota_window_close WHERE organization_id=$1 AND window_start=$2")
        .bind(FIXTURE_ORG)
        .bind(start)
        .execute(&mut control_admin)
        .await
        .expect("cleanup");

    let pool = control_pool("ledger_writer").await;
    let mut tx = pool.begin().await.expect("begin");
    let first = WindowCloseInput {
        organization_id: FIXTURE_ORG,
        window_start: start,
        window_end: end,
        plan_id: plan.into(),
        included_events: 1_000,
        billable_units: 400,
    };
    assert!(
        insert_window_close(&mut tx, &first)
            .await
            .expect("first insert")
    );
    tx.commit().await.expect("commit first");

    let mut tx = pool.begin().await.expect("begin late");
    let late = WindowCloseInput {
        billable_units: 1_500,
        ..first.clone()
    };
    assert!(
        !insert_window_close(&mut tx, &late)
            .await
            .expect("late insert")
    );
    tx.commit().await.expect("commit late");

    let billable: i64 = sqlx::query_scalar(
        "SELECT billable_units FROM quota_window_close \
         WHERE organization_id=$1 AND window_start=$2",
    )
    .bind(FIXTURE_ORG)
    .bind(start)
    .fetch_one(&mut control_admin)
    .await
    .expect("read snapshot");
    assert_eq!(billable, 400, "late must not rewrite snapshot");

    sqlx::query("DELETE FROM quota_window_close WHERE organization_id=$1 AND window_start=$2")
        .bind(FIXTURE_ORG)
        .bind(start)
        .execute(&mut control_admin)
        .await
        .ok();
}

#[tokio::test]
#[ignore = "needs METRILARK_LEDGER_CYCLE_*; journal-schema via journal_ledger.py"]
async fn reconcile_job_pass_and_window_close() {
    // S5 fix 3: job executes reconcile (match / breach) + window snapshot; repeat is idempotent.
    require_ledger_cycle_env();
    let mut control_admin = connect_control("postgres").await;
    seed_control_tenant(&mut control_admin).await;

    let plan = "ci-reconcile-job-paid";
    let plan_exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM plan WHERE id=$1)")
        .bind(plan)
        .fetch_one(&mut control_admin)
        .await
        .expect("plan exists");
    if !plan_exists {
        sqlx::query(
            "INSERT INTO plan(id,name,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,self_serve) \
             VALUES ($1,'CI reconcile paid',100000,120,150,20000,10000,true)",
        )
        .bind(plan)
        .execute(&mut control_admin)
        .await
        .expect("insert plan");
    }
    let window_start = Utc.with_ymd_and_hms(2025, 11, 1, 0, 0, 0).unwrap();
    let window_end = window_end_exclusive(window_start);
    let last_hour = last_hour_of_window(window_start);
    sqlx::query("DELETE FROM quota_window_close WHERE organization_id=$1 AND window_start=$2")
        .bind(FIXTURE_ORG)
        .bind(window_start)
        .execute(&mut control_admin)
        .await
        .ok();
    sqlx::query(
        "INSERT INTO plan_version(\
            organization_id,version,effective_from,limits_effective_at,plan_id,\
            included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit\
         ) VALUES ($1,91,$2,$2,$3,100000,120,150,20000,10000)
         ON CONFLICT (organization_id,version) DO UPDATE SET plan_id=EXCLUDED.plan_id,included_events=EXCLUDED.included_events",
    )
    .bind(FIXTURE_ORG)
    .bind(window_start)
    .bind(plan)
    .execute(&mut control_admin)
    .await
    .expect("paid plan_version");
    sqlx::query(
        "INSERT INTO usage_ledger(\
            organization_id,environment_id,env_kind,source_class,bill_class,\
            tariff_rules_version,hour_utc,units,sealed_at\
         ) VALUES ($1,$2,'production','public_browser','billable',91,$3,400,now())
         ON CONFLICT DO NOTHING",
    )
    .bind(FIXTURE_ORG)
    .bind(FIXTURE_ENVIRONMENT)
    .bind(last_hour)
    .execute(&mut control_admin)
    .await
    .expect("seed sealed hour");

    let pool = control_pool("ledger_writer").await;
    let mut tx = pool.begin().await.expect("begin");
    let written = snapshot_closed_windows_after_seal(&mut tx, last_hour)
        .await
        .expect("snapshot");
    assert!(written >= 1, "paid window must snapshot");
    tx.commit().await.expect("commit snapshot");
    let mut tx = pool.begin().await.expect("begin2");
    let again = snapshot_closed_windows_after_seal(&mut tx, last_hour)
        .await
        .expect("idempotent snapshot");
    assert_eq!(again, 0, "ON CONFLICT DO NOTHING");
    tx.commit().await.expect("commit2");
    let billable: i64 = sqlx::query_scalar(
        "SELECT billable_units FROM quota_window_close WHERE organization_id=$1 AND window_start=$2",
    )
    .bind(FIXTURE_ORG)
    .bind(window_start)
    .fetch_one(&mut control_admin)
    .await
    .expect("read snapshot");
    assert_eq!(billable, 400);
    assert_eq!(
        window_end,
        Utc.with_ymd_and_hms(2025, 12, 1, 0, 0, 0).unwrap()
    );

    // Daily reconcile job: matched CH → no breach; mismatched → breach; second run idempotent.
    let yesterday = (Utc::now().date_naive() - chrono::Duration::days(1))
        .and_hms_opt(10, 0, 0)
        .unwrap()
        .and_utc();
    sqlx::query(
        "INSERT INTO usage_ledger(\
            organization_id,environment_id,env_kind,source_class,bill_class,\
            tariff_rules_version,hour_utc,units,sealed_at\
         ) VALUES ($1,$2,'production','public_browser','billable',1,$3,3,now())
         ON CONFLICT DO NOTHING",
    )
    .bind(FIXTURE_ORG)
    .bind(FIXTURE_ENVIRONMENT)
    .bind(yesterday)
    .execute(&mut control_admin)
    .await
    .expect("seed yesterday");
    let has_cursor: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ledger_cursor WHERE epoch>=0)")
            .fetch_one(&mut control_admin)
            .await
            .expect("cursor exists");
    if !has_cursor {
        sqlx::query(
            "INSERT INTO ledger_cursor(dataset_id,activation_id,epoch,txid,seq,sealed_until) \
             VALUES ($1,$2,1,NULL,NULL,$3)",
        )
        .bind(uuid::Uuid::nil())
        .bind(uuid::Uuid::nil())
        .bind(yesterday)
        .execute(&mut control_admin)
        .await
        .expect("insert cursor");
    } else {
        sqlx::query("UPDATE ledger_cursor SET sealed_until=$1 WHERE epoch>=0")
            .bind(yesterday)
            .execute(&mut control_admin)
            .await
            .expect("sealed_until");
    }

    let journal = journal_pool("ledger_journal").await;
    let control = control_pool("ledger_writer").await;
    let job = ReconcileJob::new(journal, control, std::time::Duration::from_secs(60));
    let calls = Arc::new(AtomicUsize::new(0));
    // fetch_ch gets production envs once per pass; return the seeded hour grain.
    let match_ch = move |org, from_hour: chrono::DateTime<Utc>, _to, _envs: &[uuid::Uuid]| {
        let calls = calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![HourCount {
                hour_utc: from_hour + chrono::Duration::hours(10),
                organization_id: org,
                project_id: Some(FIXTURE_PROJECT),
                units: 3,
            }])
        }
    };
    let first = job
        .run_pass(Utc::now(), &match_ch)
        .await
        .expect("reconcile match");
    assert!(!first.skipped_leadership);
    assert_eq!(first.ch_side_breaches, 0, "{first:?}");
    let second = job
        .run_pass(Utc::now(), &match_ch)
        .await
        .expect("reconcile idempotent");
    assert_eq!(second.ch_side_breaches, 0, "{second:?}");

    let mismatch_ch = move |org, from_hour: chrono::DateTime<Utc>, _to, _envs: &[uuid::Uuid]| async move {
        Ok(vec![HourCount {
            hour_utc: from_hour + chrono::Duration::hours(10),
            organization_id: org,
            project_id: Some(FIXTURE_PROJECT),
            units: 5_000,
        }])
    };
    let breached = job
        .run_pass(Utc::now(), &mismatch_ch)
        .await
        .expect("reconcile breach");
    assert!(
        breached.ch_side_breaches >= 1,
        "expected CH breach, got {breached:?}"
    );

    sqlx::query("DELETE FROM quota_window_close WHERE organization_id=$1 AND window_start=$2")
        .bind(FIXTURE_ORG)
        .bind(window_start)
        .execute(&mut control_admin)
        .await
        .ok();
}

#[tokio::test]
#[ignore = "needs METRILARK_LEDGER_CYCLE_*; journal-schema via journal_ledger.py"]
async fn hourly_invalid_interval_maps_to_invalid_interval() {
    require_ledger_cycle_env();
    let mut journal = connect_journal("ledger_journal").await;
    // Non-hour-aligned bounds → SQLSTATE 22P02 from ready quota_usage_hourly.
    let from = Utc.with_ymd_and_hms(2026, 1, 1, 10, 30, 0).unwrap();
    let to = Utc.with_ymd_and_hms(2026, 1, 1, 11, 0, 0).unwrap();
    let request = HourlyEvidenceRequest {
        operation_id: uuid::Uuid::nil(),
        dataset_id: uuid::Uuid::nil(),
        activation_id: uuid::Uuid::nil(),
        epoch: 1,
        from_hour: from,
        to_hour: to,
        organization_scope: OrganizationScope::All,
    };
    let err = fetch_hourly_evidence(&mut journal, request)
        .await
        .expect_err("misaligned interval must fail");
    assert!(
        matches!(err, HourlyError::InvalidInterval),
        "expected InvalidInterval, got {err:?}"
    );
}

#[tokio::test]
#[ignore = "needs METRILARK_LEDGER_CYCLE_*; journal-schema via journal_ledger.py"]
async fn expire_step_monthly_live() {
    // E7: the ledger task's expire step calls ledger_expire as ledger_writer
    // with the database's own horizon, the body keeps the run monthly by the
    // audited last run, and the overdue probe sees rows past retention + 30 d.
    require_ledger_cycle_env();
    let mut control_admin = connect_control("postgres").await;
    seed_control_tenant(&mut control_admin).await;
    // Fixture: no earlier run and no restore pause in this disposable CP.
    sqlx::query("DELETE FROM operator_event WHERE action='ledger.expire'")
        .execute(&mut control_admin)
        .await
        .expect("clear expire events");
    sqlx::query("DELETE FROM maintenance_pause")
        .execute(&mut control_admin)
        .await
        .expect("clear pauses");
    let now = Utc::now();
    let threshold = expire_overdue_threshold(now).expect("threshold");
    let aged_hour = (threshold - Duration::days(1))
        .with_minute(0)
        .unwrap()
        .with_second(0)
        .unwrap()
        .with_nanosecond(0)
        .unwrap();
    let insert_aged = "INSERT INTO usage_ledger(organization_id,environment_id,env_kind,source_class,\
         bill_class,tariff_rules_version,hour_utc,units) \
         VALUES($1,$2,'production','public_browser','billable',1,$3,1)";
    sqlx::query(insert_aged)
        .bind(FIXTURE_ORG)
        .bind(FIXTURE_ENVIRONMENT)
        .bind(aged_hour)
        .execute(&mut control_admin)
        .await
        .expect("aged usage_ledger row");

    // A session TimeZone far from UTC cannot push the horizon past the floor.
    let pool = control_pool_far_from_utc("ledger_writer").await;
    let zone: String = sqlx::query_scalar("SELECT current_setting('TimeZone')")
        .fetch_one(&pool)
        .await
        .expect("session zone");
    assert_eq!(zone, "Pacific/Kiritimati");
    assert!(aged_rows_present(&pool, threshold).await.expect("probe"));
    run_expire_step(&pool, now).await;
    assert!(!aged_rows_present(&pool, threshold).await.expect("probe"));
    let expire_events = "SELECT count(*) FROM operator_event WHERE action='ledger.expire'";
    let events: i64 = sqlx::query_scalar(expire_events)
        .fetch_one(&mut control_admin)
        .await
        .expect("events");
    assert_eq!(events, 1);

    // A restart's immediate step is a no-op until the month is over.
    sqlx::query(insert_aged)
        .bind(FIXTURE_ORG)
        .bind(FIXTURE_ENVIRONMENT)
        .bind(aged_hour)
        .execute(&mut control_admin)
        .await
        .expect("aged usage_ledger row again");
    run_expire_step(&pool, now).await;
    assert!(aged_rows_present(&pool, threshold).await.expect("probe"));
    let events: i64 = sqlx::query_scalar(expire_events)
        .fetch_one(&mut control_admin)
        .await
        .expect("events");
    assert_eq!(events, 1);
    sqlx::query("DELETE FROM usage_ledger WHERE hour_utc=$1")
        .bind(aged_hour)
        .execute(&mut control_admin)
        .await
        .expect("drop aged row");

    // ledger_writer has no way around the ten-year floor.
    let refused = sqlx::query("SELECT public.ledger_expire(now() - interval '1 year')")
        .execute(&pool)
        .await
        .expect_err("horizon under ten years must be refused");
    assert!(
        refused.to_string().contains("at least 10 years"),
        "{refused}"
    );
}

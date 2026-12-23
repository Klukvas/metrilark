//! `journal.allow_degraded = off` and the reaper: terminate, never cancel.
use crate::fixture::{
    Build, Guard, Scaled, exec, failure, field, log_rows, parameter, reset, set_standby_names,
    write_skip,
};
use crate::support::{
    Batch, Event, Standby, await_activity, backend_alive, count_events, env, environment, event_id,
    harness, production, sqlstate,
};
use metrilark_ingestion::journal_pg::{EngineError, Persistence, TestHooks};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{Connection, PgConnection, PgPool};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

async fn set_flag(admin: &PgPool, value: &str) {
    let database = env("METRILARK_E4_DATABASE");
    exec(
        admin,
        &format!("ALTER DATABASE \"{database}\" SET journal.allow_degraded = '{value}'"),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn allow_degraded_off_never_degrades_and_the_reaper_ends_the_syncrep_wait() {
    let admin = reset().await;
    // An invalid value fails closed (reported as an error, behaves as off).
    set_flag(&admin, "enabled").await;
    let invalid = Guard::on_primary(Build::Plain, Scaled::default()).await;
    let line = invalid
        .await_event("journal_guard_allow_degraded", Duration::ZERO)
        .await;
    assert!(
        line.contains("\"level\":\"ERROR\"") && line.contains("\"guard_value\":\"invalid\""),
        "{line}"
    );
    invalid.kill().await;
    // Any PostgreSQL boolean spelling, case-insensitive: FALSE is off.
    set_flag(&admin, "FALSE").await;
    let guard = Guard::on_primary(Build::Plain, Scaled::default()).await;
    assert!(
        guard
            .await_event("journal_guard_allow_degraded", Duration::ZERO)
            .await
            .contains("\"guard_value\":\"off\"")
    );
    let writer = Arc::new(harness(1, production(), TestHooks::default()).await);
    let batch = Batch::new(environment(), vec![Event::new(&event_id("reaped"))]);
    let mut standby = Standby::stop();
    let started = Instant::now();
    let task = {
        let (writer, batch) = (Arc::clone(&writer), batch.clone());
        tokio::spawn(async move { write_skip(&writer, &batch).await })
    };
    let pid = await_activity(&admin, "wait_event = 'SyncRep'").await;
    let refused = guard
        .await_event("journal_guard_degrade_forbidden", Duration::from_secs(14))
        .await;
    assert!(refused.contains("\"level\":\"ERROR\""), "{refused}");
    // Terminated after 20 s in SyncRep: EOF at the engine, never a COMMIT ACK.
    let error = failure(task.await.expect("join"));
    let elapsed = started.elapsed();
    assert_eq!(
        error,
        EngineError::CommitUnknown,
        "EOF, not COMMIT + WARNING 01000"
    );
    assert_eq!(error.disposition().persistence, Persistence::Unknown);
    assert!(
        (Duration::from_secs(20)..Duration::from_secs(25)).contains(&elapsed),
        "{elapsed:?}"
    );
    let reaped = guard
        .await_event("journal_guard_terminated", Duration::from_secs(2))
        .await;
    assert_eq!(
        (field(&reaped, "guard_pid"), field(&reaped, "guard_role")),
        (serde_json::json!(pid), serde_json::json!("ingest_writer")),
        "{reaped}"
    );
    assert_eq!(writer.engine.discarded_connections(), 1);
    assert!(!backend_alive(&admin, pid).await);
    assert_eq!(
        (parameter(&admin).await, log_rows(&admin).await),
        ("journal_standby".into(), vec![])
    );
    // The terminated COMMIT was written locally: visible, never acknowledged.
    let visible = Instant::now() + Duration::from_secs(10);
    while count_events(&admin, &batch.events[0].id).await != 1 {
        assert!(
            Instant::now() < visible,
            "terminated SyncRep commit is visible locally"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    standby.resume();
    guard.kill().await;
    // Start-up with '' and no degraded row: restored, reported, no row.
    set_standby_names(&admin, "").await;
    let restore = Guard::on_primary(Build::Plain, Scaled::default()).await;
    assert!(
        restore
            .await_event("journal_guard_reconciled", Duration::ZERO)
            .await
            .contains("restore_synchronous")
    );
    restore
        .await_event("journal_guard_restored_synchronous", Duration::ZERO)
        .await;
    crate::fixture::await_parameter(&admin, "journal_standby").await;
    assert_eq!(log_rows(&admin).await, vec![]);
    restore.kill().await;
    reset().await;
}

async fn session(role: &str, with_xid: bool) -> (PgConnection, i32) {
    let url = env("METRILARK_E3_ADMIN_URL").replacen("postgres@", &format!("{role}@"), 1);
    let options = PgConnectOptions::from_str(&url)
        .expect("url")
        .ssl_mode(PgSslMode::Disable);
    let mut connection = PgConnection::connect_with(&options).await.expect("LOGIN");
    // Role timeouts are defaults a session may raise (ADR-0001 §7): only the
    // reaper may end these transactions here.
    crate::support::exec(&mut connection, "SET statement_timeout = 0; SET transaction_timeout = 0; SET idle_in_transaction_session_timeout = 0")
        .await
        .expect("session timeouts");
    crate::support::exec(&mut connection, "BEGIN")
        .await
        .expect("begin");
    let statement = if with_xid {
        "SELECT pg_current_xact_id()"
    } else {
        "SELECT 1"
    };
    crate::support::exec(&mut connection, statement)
        .await
        .expect("xact");
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut connection)
        .await
        .expect("pid");
    (connection, pid)
}

/// The next statement of a terminated session: 57P01 or EOF, never 57014.
async fn terminated(connection: &mut PgConnection) {
    let error = sqlx::query("SELECT 1")
        .execute(connection)
        .await
        .expect_err("terminated");
    let state = sqlstate(&error);
    assert!(
        state == "57P01" || state.is_empty(),
        "terminate (57P01/EOF), not cancel: {state}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e4.py"]
async fn reaper_terminates_only_old_target_transactions() {
    let admin = reset().await;
    // journal_maint and budget_sampler are product LOGIN roles with CONNECT
    // since S5/S6. A TemporaryLogin revoke would leave journal_maint NOLOGIN
    // on the shared E3/E4 cluster.
    let scaled = Scaled {
        sampler_xact_ms: Some(30_000),
        ..Scaled::default()
    };
    let guard = Guard::on_primary(Build::Hooks, scaled).await;
    let t0 = Instant::now();
    let (mut sampler_xid, sampler_xid_pid) = session("budget_sampler", true).await;
    let (mut sampler_plain, sampler_plain_pid) = session("budget_sampler", false).await;
    let (_maint_plain, maint_plain_pid) = session("journal_maint", false).await;
    let (_foreign, foreign_pid) = session("postgres", true).await;
    tokio::time::sleep(Duration::from_secs(12)).await;
    let (mut maint_young, maint_young_pid) = session("journal_maint", true).await;
    // xid older than 20 s: terminated; the younger one survives the pass.
    while backend_alive(&admin, sampler_xid_pid).await {
        assert!(
            t0.elapsed() < Duration::from_secs(24),
            "xid transaction > 20 s reaped"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(t0.elapsed() >= Duration::from_secs(20));
    terminated(&mut sampler_xid).await;
    for pid in [
        maint_young_pid,
        sampler_plain_pid,
        maint_plain_pid,
        foreign_pid,
    ] {
        assert!(
            backend_alive(&admin, pid).await,
            "{pid} is below its bound or not a target"
        );
    }
    // Any budget_sampler transaction past the (scaled) 11 min bound.
    while backend_alive(&admin, sampler_plain_pid).await {
        assert!(
            t0.elapsed() < Duration::from_secs(34),
            "sampler transaction > bound reaped"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    terminated(&mut sampler_plain).await;
    // The younger maint xid reaches 20 s too; a no-xid maint and postgres never.
    while backend_alive(&admin, maint_young_pid).await {
        assert!(t0.elapsed() < Duration::from_secs(36));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    terminated(&mut maint_young).await;
    for pid in [maint_plain_pid, foreign_pid] {
        assert!(
            backend_alive(&admin, pid).await,
            "{pid} is not a reaper target"
        );
    }
    let roles: Vec<String> = guard.events("journal_guard_terminated");
    assert_eq!(roles.len(), 3, "{roles:?}");
    guard.kill().await;
    set_standby_names(&admin, "journal_standby").await;
}

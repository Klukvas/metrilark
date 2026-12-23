//! D7 (1): the sampler runs only as the actual `budget_sampler` LOGIN with
//! `synchronous_commit = local`; every product statement it issues (cycle,
//! recount, keys, audit, retention) is allowed, and from its own leader
//! transaction each right outside the allowlist is refused (42501). The full
//! per-column matrix is SQL-level in `journal_s6.py`; this is the Rust path.
use crate::fixture::{Rows, eventually, insert, leader_pid, now, organization, reset, settle};
use crate::sampler::{Recorder, Sampler, config, configured, fast, login, options};
use metrilark_ingestion::budget_sampler::{
    AuditThresholds, CYCLE_BYTES, CYCLE_ROWS, Lane, SamplerError, SamplerTestHooks, SamplerTimings,
};
use sqlx::Connection;
use std::time::Duration;

const ALLOWED: [&str; 16] = [
    "SELECT txid, seq, accepted_at, organization_id, project_id, env_kind, source_class, bill_class, record_bytes FROM journal.event LIMIT 1",
    "SELECT dataset_id, activation_id, epoch, txid, seq FROM journal.journal_cursor",
    "SELECT * FROM journal.journal_meta",
    "SELECT * FROM journal.durability_log LIMIT 1",
    "SELECT * FROM journal.guard_disk",
    "SELECT * FROM journal.ledger_position",
    "SELECT * FROM journal.org_processed_bytes LIMIT 1",
    "SELECT count(*) FROM journal.key_stats()",
    "SELECT * FROM journal.db_size()",
    "UPDATE journal.budget_snapshot SET written_at = written_at WHERE false",
    "UPDATE journal.sampler_cursor SET seq = seq WHERE false",
    "INSERT INTO journal.org_accepted_bytes (organization_id, lane, bytes) VALUES ('70000000-0000-4000-8000-00000000e6ff', 1, 0)",
    "DELETE FROM journal.quota_usage WHERE false",
    "DELETE FROM journal.key_usage WHERE false",
    "DELETE FROM journal.ingest_heartbeat WHERE false",
    "UPDATE journal.key_usage SET keys = keys WHERE false",
];

const DENIED: [&str; 20] = [
    "SELECT payload FROM journal.event LIMIT 1",
    "SELECT event_id FROM journal.event LIMIT 1",
    "SELECT environment_id FROM journal.event LIMIT 1",
    "SELECT has_business_key FROM journal.event LIMIT 1",
    "SELECT certificate_kind FROM journal.journal_cursor",
    "SELECT count(*) FROM journal.dedup_event_key",
    "SELECT count(*) FROM journal.dedup_business_key",
    "SELECT count(*) FROM journal.processing_highwater",
    "DELETE FROM journal.budget_snapshot WHERE false",
    "DELETE FROM journal.sampler_cursor WHERE false",
    "DELETE FROM journal.org_accepted_bytes WHERE false",
    "TRUNCATE journal.quota_usage",
    "INSERT INTO journal.durability_log (mode, at) VALUES ('degraded', now())",
    "UPDATE journal.guard_disk SET free_bytes = 0 WHERE false",
    "UPDATE journal.journal_meta SET operation_id = NULL WHERE false",
    "UPDATE journal.org_processed_bytes SET bytes = 0 WHERE false",
    "SELECT * FROM journal.quota_usage_hourly(now(), now())",
    "SELECT count(*) FROM pg_catalog.pg_ls_waldir()",
    "SET ROLE journal_owner",
    "SELECT nextval('journal.event_seq')",
];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn sampler_refuses_a_foreign_login_or_commit_mode() {
    reset().await;
    let foreign = Sampler::start_with(
        login("ingest_writer"),
        config("e6-rights"),
        Recorder::default(),
        SamplerTestHooks::default(),
    );
    assert_eq!(
        foreign.exit(Duration::from_secs(20)).await,
        Err(SamplerError::SessionInvariant("session_user"))
    );
    let synchronous = Sampler::start_with(
        options().options([("synchronous_commit", "on")]),
        config("e6-rights"),
        Recorder::default(),
        SamplerTestHooks::default(),
    );
    assert_eq!(
        synchronous.exit(Duration::from_secs(20)).await,
        Err(SamplerError::SessionInvariant("synchronous_commit"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn leader_transaction_has_exactly_the_sampler_rights() {
    let admin = reset().await;
    let last = insert(
        &admin,
        &[Rows::new(
            organization(1),
            Lane::Main,
            640,
            now(&admin).await,
        )],
    )
    .await;
    let hook = Recorder::default();
    *hook.probes.lock().expect("probes") =
        Some(ALLOWED.iter().chain(DENIED.iter()).copied().collect());
    // Every product step within the run: recount, keys, closed sweep, audit.
    let timings = SamplerTimings {
        closed_key_every: Duration::from_secs(1),
        audit_every: Duration::from_secs(2),
        ..fast()
    };
    let thresholds = AuditThresholds {
        mismatch_permille: 200,
        min_compare_bytes: 1,
    };
    let config = configured("e6-rights", timings, (CYCLE_ROWS, CYCLE_BYTES), thresholds);
    let sampler = Sampler::start(config, hook.clone(), SamplerTestHooks::default());
    settle(&admin, &last).await;
    crate::fixture::eventually("audit compared", Duration::from_secs(20), || async {
        sampler.count("budget_sampler_size_mismatch") > 0
    })
    .await;
    let probed = hook.probed();
    assert_eq!(probed.len(), ALLOWED.len() + DENIED.len());
    for (statement, outcome) in &probed {
        let expected = if ALLOWED.contains(statement) {
            "ok"
        } else {
            "42501"
        };
        assert_eq!(outcome, expected, "{statement}");
    }
    assert_eq!(
        sampler.count("budget_sampler_step_failed"),
        0,
        "{:?}",
        sampler.lines()
    );
    let roles: Vec<String> = sqlx::query_scalar("SELECT DISTINCT usename::text FROM pg_stat_activity WHERE pid = (SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND classid = 10601 AND objid = 5 AND granted)")
        .fetch_all(&admin)
        .await
        .expect("leader role");
    assert_eq!(roles, ["budget_sampler"]);
    sampler.stop().await.expect("stop");
}

/// 2-31: direct advisory functions are revoked from PUBLIC. Under the actual
/// LOGIN roles nobody takes a class 10601 key directly or through another
/// role's leader function (42501); the product sampler leads through its own
/// `journal.sampler_leader_try()` and keeps the key.
const FOREIGN_KEYS: [(&str, &[&str]); 4] = [
    (
        "ingest_writer",
        &[
            "SELECT pg_catalog.pg_try_advisory_lock(10601, 5)",
            "SELECT pg_catalog.pg_advisory_lock_shared(10601, 5)",
            "SELECT pg_catalog.pg_try_advisory_lock(10601, 3)",
            "SELECT journal.sampler_leader_try()",
            "SELECT journal.lifecycle_leader_try()",
            "SELECT journal.cleanup_leader_try()",
        ],
    ),
    (
        "journal_guard",
        &[
            "SELECT pg_catalog.pg_try_advisory_lock(10601, 5)",
            "SELECT pg_catalog.pg_advisory_lock(10601, 4)",
            "SELECT journal.sampler_leader_try()",
            "SELECT journal.processing_leader_try()",
        ],
    ),
    (
        "journal_maint",
        &[
            "SELECT pg_catalog.pg_try_advisory_lock(10601, 5)",
            "SELECT pg_catalog.pg_try_advisory_lock_shared(10601, 5)",
            "SELECT journal.sampler_leader_try()",
            "SELECT journal.processing_leader_try()",
        ],
    ),
    (
        "budget_sampler",
        &[
            "SELECT pg_catalog.pg_try_advisory_lock(10601, 3)",
            "SELECT pg_catalog.pg_advisory_lock(10601, 4)",
            "SELECT pg_catalog.pg_advisory_unlock(10601, 5)",
            "SELECT journal.lifecycle_leader_try()",
            "SELECT journal.cleanup_leader_try()",
            "SELECT journal.cleanup_leader_release()",
            "SELECT journal.processing_leader_try()",
        ],
    ),
];

/// Whether `journal_maint` may log in and has CONNECT on this database.
async fn maint_login(admin: &sqlx::PgPool) -> (bool, bool) {
    sqlx::query_as("SELECT r.rolcanlogin, pg_catalog.has_database_privilege(r.oid, pg_catalog.current_database(), 'CONNECT') FROM pg_catalog.pg_roles r WHERE r.rolname = 'journal_maint'")
        .fetch_one(admin)
        .await
        .expect("journal_maint login state")
}

async fn set_maint_login(admin: &sqlx::PgPool, (login, connect): (bool, bool)) {
    let role = if login {
        "ALTER ROLE journal_maint LOGIN"
    } else {
        "ALTER ROLE journal_maint NOLOGIN"
    };
    let database = if connect {
        "DO $connect$ BEGIN EXECUTE format('GRANT CONNECT ON DATABASE %I TO journal_maint', current_database()); END $connect$"
    } else {
        "DO $connect$ BEGIN EXECUTE format('REVOKE CONNECT ON DATABASE %I FROM journal_maint', current_database()); END $connect$"
    };
    for statement in [role, database] {
        sqlx::raw_sql(statement)
            .execute(admin)
            .await
            .expect("journal_maint login");
    }
}

/// Every statement of `FOREIGN_KEYS` that did not end with 42501 under its
/// role; a role that could not log in counts as one.
async fn foreign_key_failures() -> Vec<String> {
    let mut failures = Vec::new();
    for (role, statements) in FOREIGN_KEYS {
        let mut connection = match sqlx::PgConnection::connect_with(&login(role)).await {
            Ok(connection) => connection,
            Err(error) => {
                failures.push(format!("{role}: {error}"));
                continue;
            }
        };
        for &statement in statements {
            let code = match sqlx::query(statement).execute(&mut connection).await {
                Ok(_) => Some("accepted".to_owned()),
                Err(error) => error
                    .as_database_error()
                    .and_then(|database| database.code())
                    .map(|code| code.into_owned()),
            };
            if code.as_deref() != Some("42501") {
                failures.push(format!("{role}: {statement}: {code:?}"));
            }
        }
        if let Err(error) = connection.close().await {
            failures.push(format!("{role}: close: {error}"));
        }
    }
    failures
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn foreign_keys_are_refused_and_the_sampler_leads_through_its_function() {
    let admin = reset().await;
    // journal_maint is a product LOGIN, but the E4 gate before this one on the
    // same cluster ends by taking its login and CONNECT away. The state found
    // here is put back before the assertions, so a failure leaves it as it was.
    let found = maint_login(&admin).await;
    set_maint_login(&admin, (true, true)).await;
    let sampler = Sampler::plain("e6-keys");
    eventually("sampler leader", Duration::from_secs(20), || async {
        leader_pid(&admin).await.is_some()
    })
    .await;
    let leader = leader_pid(&admin).await;
    let failures = foreign_key_failures().await;
    set_maint_login(&admin, found).await;
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(maint_login(&admin).await, found);
    let holder: (String, String) = sqlx::query_as("SELECT a.usename::text, l.mode FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid WHERE l.locktype = 'advisory' AND l.classid = 10601 AND l.objid = 5 AND l.objsubid = 2 AND l.granted")
        .fetch_one(&admin)
        .await
        .expect("sampler leader");
    assert_eq!(
        holder,
        ("budget_sampler".to_owned(), "ExclusiveLock".to_owned())
    );
    assert_eq!(leader_pid(&admin).await, leader, "the leader kept its key");
    assert_eq!(
        sampler.count("budget_sampler_step_failed"),
        0,
        "{:?}",
        sampler.lines()
    );
    sampler.stop().await.expect("stop");
}

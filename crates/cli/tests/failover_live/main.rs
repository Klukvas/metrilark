//! 4-07 S10: `metrilark maintenance pause|resume` and `auth revoke-all|
//! expire-tokens` as processes under the `cp_failover` login against a live
//! migrated control plane (`scripts/ci.sh --only integration`). ADR-0008
//! п. 14 step 5 runs them on any restore, PITR or promote: the commands do
//! not ask which, so one seeded copy stands for both.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;
mod seed;

use fixture::Database;
use metrilark_ops::restore::cp_failover::{Failover, FailoverError, MaintenanceJob};
use seed::Source;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::process::{Command, Output};

fn variable(key: &str) -> Option<String> {
    std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok()
}

fn password() -> String {
    variable("PASSWORD").expect("METRILARK__CONTROL_DB__PASSWORD")
}

async fn database(db: &PgPool) -> String {
    sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .expect("database")
}

async fn failover_env(db: &PgPool) -> Vec<(String, String)> {
    // The fixture's roles are its own: the login gets the superuser's password.
    fixture::set_login_password("cp_failover").await;
    [
        (
            "HOST",
            variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()),
        ),
        (
            "PORT",
            variable("PORT").unwrap_or_else(|| "5432".to_owned()),
        ),
        ("DATABASE", database(db).await),
        ("PASSWORD", password()),
    ]
    .into_iter()
    .map(|(key, value)| (format!("METRILARK__FAILOVER_DB__{key}"), value))
    .collect()
}

/// A pool under another login, for the library calls the CLI never makes.
async fn pool_as(db: &PgPool, role: &str) -> PgPool {
    fixture::set_login_password(role).await;
    let options = PgConnectOptions::new()
        .host(&variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()))
        .port(variable("PORT").map_or(5432, |port| port.parse().expect("port")))
        .username(role)
        .password(&password())
        .database(&database(db).await);
    PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("login pool")
}

fn cli(args: &[&str], env: &[(String, String)]) -> String {
    let output: Output = Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(args)
        .envs(env.iter().map(|(key, value)| (key, value)))
        .output()
        .expect("run CLI process");
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf-8")
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn maintenance_pause_command_audited_under_cp_failover() {
    let database = Database::new().await;
    let db = &database.admin;
    let env = failover_env(db).await;
    let pause = ["maintenance", "pause", "all", "--reason", "restore drill"];
    let resume = ["maintenance", "resume", "all"];

    assert_eq!(cli(&pause, &env), "maintenance paused: job=all\n");
    assert_eq!(cli(&pause, &env), "maintenance already paused: job=all\n");
    let row: (String, String) =
        sqlx::query_as("SELECT reason,actor FROM public.maintenance_pause WHERE job='all'")
            .fetch_one(db)
            .await
            .expect("pause row");
    assert_eq!(row, ("restore drill".to_owned(), "cp_failover".to_owned()));
    assert_eq!(cli(&resume, &env), "maintenance resumed: job=all\n");
    assert_eq!(cli(&resume, &env), "maintenance not paused: job=all\n");
    assert_eq!(
        seed::count(db, "SELECT count(*) FROM public.maintenance_pause").await,
        0
    );
    assert_eq!(
        changed(seed::audit(db, "maintenance.pause").await),
        [true, false]
    );
    assert_eq!(
        changed(seed::audit(db, "maintenance.resume").await),
        [true, false]
    );

    operator_cannot_pause(db).await;
}

/// `changed` of each audited pause or resume of job `all`, oldest first.
fn changed(events: Vec<(String, String)>) -> Vec<bool> {
    events
        .into_iter()
        .map(|(details, actor)| {
            assert_eq!(actor, "operator");
            assert!(details.contains(r#""job": "all""#), "{details}");
            details.contains(r#""changed": true"#)
        })
        .collect()
}

/// The operator's own login cannot pause: the grant is cp_failover's.
async fn operator_cannot_pause(db: &PgPool) {
    let operator = Failover::new(pool_as(db, "cp_operator_cli").await);
    let refused = operator
        .pause(MaintenanceJob::DeletionRunner, "drill")
        .await;
    assert_eq!(refused, Err(FailoverError("db_permission_denied")));
    assert_eq!(
        seed::count(db, "SELECT count(*) FROM public.maintenance_pause").await,
        0
    );
    assert_eq!(seed::audit(db, "maintenance.pause").await.len(), 2);
    operator.close().await;
}

struct Copy {
    old_invitation: uuid::Uuid,
    recent_invitation: uuid::Uuid,
    pending_invitation: uuid::Uuid,
}

/// Three live sessions and one revoked at logout; one live token of each
/// kind and a consumed one; invitations closed 31 and 29 days ago and one
/// still pending.
async fn restored_copy(db: &PgPool) -> Copy {
    let (first, second) = (seed::user(db).await, seed::user(db).await);
    seed::session(db, first, None).await;
    seed::session(db, first, None).await;
    seed::session(db, second, None).await;
    seed::session(db, second, Some("logout")).await;
    let org = seed::organization(db, first).await;
    let old_invitation = seed::invitation(db, org, first, Some(31)).await;
    let recent_invitation = seed::invitation(db, org, first, Some(29)).await;
    let pending_invitation = seed::invitation(db, org, first, None).await;
    let registration = seed::registration(db).await;
    for (kind, source) in [
        ("invitation", Source::Invitation(pending_invitation)),
        ("recovery", Source::User(first)),
        ("registration", Source::Registration(registration)),
        ("email_change", Source::User(second)),
    ] {
        seed::token(db, kind, source, false).await;
    }
    seed::token(db, "email_change", Source::User(first), true).await;
    Copy {
        old_invitation,
        recent_invitation,
        pending_invitation,
    }
}

const LIVE_SESSIONS: &str = "SELECT count(*) FROM public.auth_session WHERE revoked_at IS NULL";
const RESTORE_REVOKED: &str =
    "SELECT count(*) FROM public.auth_session WHERE revoke_reason='restore'";
const LIVE_TOKENS: &str =
    "SELECT count(*) FROM public.one_time_token WHERE consumed_at IS NULL AND expires_at>now()";
const CONSUMED_KEPT: &str =
    "SELECT count(*) FROM public.one_time_token WHERE consumed_at IS NOT NULL AND expires_at>now()";
const PENDING_ADDRESSES: &str = "SELECT count(*) FROM public.one_time_token WHERE new_email IS NOT NULL OR new_email_canonical IS NOT NULL";

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn auth_revoke_all_and_expire_tokens_on_any_restore() {
    let database = Database::new().await;
    let db = &database.admin;
    let env = failover_env(db).await;
    let copy = restored_copy(db).await;

    assert_eq!(
        cli(&["auth", "revoke-all"], &env),
        "all sessions revoked: sessions=3\n"
    );
    assert_eq!(seed::count(db, LIVE_SESSIONS).await, 0);
    assert_eq!(seed::count(db, RESTORE_REVOKED).await, 3);
    assert_eq!(
        cli(&["auth", "expire-tokens"], &env),
        "tokens expired: tokens=4 email_change_tokens=2 invitation_addresses=1\n"
    );
    assert_eq!(seed::count(db, LIVE_TOKENS).await, 0);
    assert_eq!(seed::count(db, PENDING_ADDRESSES).await, 0);
    // A used token keeps its expiry: nothing to close.
    assert_eq!(seed::count(db, CONSUMED_KEPT).await, 1);
    assert_eq!(
        seed::invitation_address(db, copy.old_invitation).await,
        None
    );
    assert!(
        seed::invitation_address(db, copy.recent_invitation)
            .await
            .is_some()
    );
    assert!(
        seed::invitation_address(db, copy.pending_invitation)
            .await
            .is_some()
    );
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn auth_commands_idempotent_and_audited() {
    let database = Database::new().await;
    let db = &database.admin;
    let env = failover_env(db).await;
    restored_copy(db).await;

    cli(&["auth", "revoke-all"], &env);
    cli(&["auth", "expire-tokens"], &env);
    assert_eq!(
        cli(&["auth", "revoke-all"], &env),
        "all sessions revoked: sessions=0\n"
    );
    // The scrubs match the same rows again and leave them NULL.
    assert_eq!(
        cli(&["auth", "expire-tokens"], &env),
        "tokens expired: tokens=0 email_change_tokens=2 invitation_addresses=1\n"
    );
    assert_eq!(seed::count(db, RESTORE_REVOKED).await, 3);
    assert_eq!(seed::count(db, LIVE_TOKENS).await, 0);
    assert_eq!(seed::count(db, PENDING_ADDRESSES).await, 0);

    let revokes = seed::audit(db, "auth.revoke_all").await;
    let details: Vec<&str> = revokes
        .iter()
        .map(|(details, _)| details.as_str())
        .collect();
    assert_eq!(details, [r#"{"sessions": 3}"#, r#"{"sessions": 0}"#]);
    let expiries = seed::audit(db, "auth.expire_tokens").await;
    assert_eq!(expiries.len(), 2);
    assert!(
        expiries[0].0.contains(r#""tokens": 4"#),
        "{}",
        expiries[0].0
    );
    assert!(
        expiries[1].0.contains(r#""tokens": 0"#),
        "{}",
        expiries[1].0
    );
    assert!(
        revokes
            .iter()
            .chain(&expiries)
            .all(|(_, actor)| actor == "operator")
    );
}

/// 4-07 S15: the receiver of `SeedProducer::on_event` writes each event as
/// one `restore.run` row under the real `cp_failover` login, codes only.
#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn restore_seed_events_are_restore_run_rows() {
    use metrilark_ingestion::budget_sampler::seed::SeedEvent;
    let database = Database::new().await;
    let db = &database.admin;
    let failover = Failover::new(pool_as(db, "cp_failover").await);
    let operation = uuid::Uuid::new_v4();
    let log = failover.seed_events(operation);
    let mut on_event = log.callback();
    on_event(SeedEvent::CpWaitingTooLong);
    on_event(SeedEvent::RollbackFailed {
        sqlstate: Some("57P01".into()),
    });
    assert_eq!(log.finish().await, Ok(2));
    let rows = seed::audit(db, "restore.run").await;
    assert_eq!(rows.len(), 2);
    for ((details, actor), code) in rows.iter().zip([
        "budget_sampler_seed_cp_waiting_too_long",
        "budget_sampler_seed_rollback_failed",
    ]) {
        assert_eq!(actor, "operator");
        let details: serde_json::Value = serde_json::from_str(details).expect("details json");
        assert_eq!(details["step"], "seed");
        assert_eq!(details["event"], code);
        assert_eq!(details["operation_id"], operation.to_string());
    }
    on_event(SeedEvent::CpWaitingTooLong);
    assert_eq!(
        seed::audit(db, "restore.run").await.len(),
        2,
        "after finish nothing is written"
    );
    failover.close().await;
}

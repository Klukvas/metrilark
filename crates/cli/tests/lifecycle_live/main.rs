//! 4-06 S15: `metrilark deletion run --now --skip-grace` as a process against
//! a live migrated control plane (`scripts/ci.sh --only integration`): the
//! break-glass fence under the operator's own login, with the same effects
//! as the runner's fence.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;
#[allow(dead_code)]
#[path = "../../../storage/tests/billing_schema_live/lifecycle.rs"]
mod lifecycle;
#[allow(dead_code)]
#[path = "../../../storage/tests/lifecycle_fence_live/seed.rs"]
mod seed;

use fixture::Database;
use lifecycle::{Subscription, organization, request, subscribe};
use seed::{provider_calls, state};
use sqlx::PgPool;
use std::process::{Command, Output};

fn variable(key: &str) -> Option<String> {
    std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok()
}

/// The fixture's roles are its own (it refuses a cluster with CP roles), so
/// the operator login gets the superuser's password for the test.
async fn operator_env(db: &PgPool) -> Vec<(String, String)> {
    let password = variable("PASSWORD").expect("METRILARK__CONTROL_DB__PASSWORD");
    fixture::set_login_password("cp_operator_cli").await;
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .expect("database");
    [
        (
            "HOST",
            variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()),
        ),
        (
            "PORT",
            variable("PORT").unwrap_or_else(|| "5432".to_owned()),
        ),
        ("DATABASE", database),
        ("PASSWORD", password),
    ]
    .into_iter()
    .map(|(key, value)| (format!("METRILARK__OPERATOR_DB__{key}"), value))
    .collect()
}

fn cli(args: &[&str], env: &[(String, String)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(args)
        .envs(env.iter().map(|(key, value)| (key, value)))
        .output()
        .expect("run CLI process")
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn break_glass_fence_queues_subscription_cancel() {
    let database = Database::new().await;
    let db = &database.admin;
    let env = operator_env(db).await;
    let org = organization(db).await;
    subscribe(db, org, Subscription::Active).await;
    let job = request(db, org).await;
    let organization = org.id.to_string();
    let args = [
        "deletion",
        "run",
        "--now",
        "--skip-grace",
        "--organization",
        organization.as_str(),
        "--request-ref",
        "REQ-2026-17",
    ];

    let first = cli(&args, &env);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let printed = String::from_utf8(first.stdout).expect("utf-8");
    assert!(
        printed.starts_with("deletion fenced: registry_seq="),
        "{printed}"
    );
    assert_eq!(state(db, job).await, "deleting.fenced");
    assert_eq!(provider_calls(db, job, "cancel_now").await, 1);

    // A repeat prints the same entry and queues nothing more.
    let again = cli(&args, &env);
    assert!(again.status.success());
    assert_eq!(String::from_utf8(again.stdout).expect("utf-8"), printed);
    assert_eq!(provider_calls(db, job, "cancel_now").await, 1);

    // Without the request reference nothing runs at all.
    let refused = cli(&args[..6], &env);
    assert_eq!(refused.stderr, b"invalid_arguments\n");
}

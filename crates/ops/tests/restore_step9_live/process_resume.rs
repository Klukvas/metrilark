//! A fresh operator process with no inventory, creator state or worker
//! access. Only the disposable container installs a registered actor.
use super::*;
use sqlx::{
    AssertSqlSafe,
    postgres::{PgConnectOptions, PgPoolOptions},
};

const DATABASE: &str = "METRILARK_TEST_RESUME_DB";
const PASSWORD: &str = "METRILARK_TEST_RESUME_LOGIN";
const HISTORY: &str = "METRILARK_TEST_RESUME_MANIFESTS";
const ID: &str = "METRILARK_TEST_RESUME_OPERATION";

pub(super) async fn check(admin: &PgPool, database: &str, operation: Uuid, expected: ReceiptRef) {
    assert_eq!(launch(admin, database, operation, None).await, expected);
}

pub(super) async fn collect(
    admin: &PgPool,
    operation: Uuid,
    history: &crate::archive_http::History,
) -> ReceiptRef {
    let db: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(admin)
        .await
        .unwrap();
    launch(admin, &db, operation, Some(history)).await
}

async fn launch(
    admin: &PgPool,
    database: &str,
    operation: Uuid,
    history: Option<&crate::archive_http::History>,
) -> ReceiptRef {
    assert!(database.starts_with("salt_rotator_billing_"));
    assert_eq!(
        env::var("METRILARK_TEST_HOURS_HOST").unwrap(),
        "isolated-linux"
    );
    let password = Uuid::new_v4().simple().to_string();
    sqlx::raw_sql(AssertSqlSafe(format!(
        "ALTER ROLE cp_failover PASSWORD '{password}'"
    )))
    .execute(admin)
    .await
    .unwrap();
    let dir = env::temp_dir().join(format!("resume-{}", Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let tmp = Temp(dir.canonicalize().unwrap());
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .current_dir(&tmp.0)
        .env_clear()
        .env(MODE, "resume-hours")
        .env(DATABASE, database)
        .env(PASSWORD, password)
        .env(ID, operation.to_string())
        .args([
            "--exact",
            TEST,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ]);
    if let Some(history) = history {
        child.env(HISTORY, serde_json::to_string(history).unwrap());
    }
    assert!(child.status().unwrap().success());
    let actual: ReceiptRef =
        serde_json::from_slice(&fs::read(tmp.0.join("confirmed")).unwrap()).unwrap();
    actual
}

pub(super) async fn run() {
    assert_eq!(std::env::consts::OS, "linux");
    assert!(rustix::process::geteuid().is_root());
    assert_eq!(fs::read_dir(".").unwrap().count(), 0);
    for key in [
        "METRILARK__CONTROL_DB__PASSWORD",
        live::PASSWORD,
        "METRILARK_TEST_ANALYTICS_KEY",
    ] {
        assert!(env::var_os(key).is_none());
    }
    let database = env::var(DATABASE).unwrap();
    assert!(database.starts_with("salt_rotator_billing_"));
    let connection = PgConnectOptions::new_without_pgpass()
        .host("127.0.0.1")
        .port(5432)
        .database(&database)
        .username("cp_failover")
        .password(&env::var(PASSWORD).unwrap());
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(connection)
        .await
        .unwrap();
    let cp = Failover::new(pool.clone());
    let id = Uuid::parse_str(&env::var(ID).unwrap()).unwrap();
    if let Ok(bytes) = env::var(HISTORY) {
        let manifests: crate::archive_http::History = serde_json::from_str(&bytes).unwrap();
        let copy = cp
            .reopen_live_archive(id, &manifests, chrono::Utc::now())
            .await
            .unwrap();
        let proof = Box::pin(cp.collect_live_hours_on(id, None, &copy, Endpoint::Local(Slot::A)))
            .await
            .unwrap();
        let (_, pin) = proof.encode().unwrap();
        fs::write("confirmed", serde_json::to_vec(&pin).unwrap()).unwrap();
        pool.close().await;
        return;
    }
    let proof = cp
        .resume_live_hours_on(id, None, Endpoint::Local(Slot::A))
        .await
        .unwrap();
    let (_, pin) = proof.encode().unwrap();
    let summary = Box::pin(cp.compare_live_hours_on(id, None, Endpoint::Local(Slot::A)))
        .await
        .unwrap();
    assert_eq!(
        summary,
        json!({"archive_days":1,"sealed_rows":1,"analytics_checked":1})
    );
    fs::write("confirmed", serde_json::to_vec(&pin).unwrap()).unwrap();
    pool.close().await;
}

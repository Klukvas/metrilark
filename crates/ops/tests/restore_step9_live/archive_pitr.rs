//! Named control-plane recovery on the second port of the same disposable
//! PostgreSQL container. The operator gets no handle to the original port.
use super::*;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::{env, fs};

const SOCKET: &str = "METRILARK_TEST_PITR_SOCKET";
const REPLAY: &str = "METRILARK_TEST_PITR_RESTORED";

pub(super) async fn mark(db: &PgPool, root: &Path) {
    if env::var_os(SOCKET).is_none() {
        return;
    }
    let info:(String,String,i64)=sqlx::query_as("SELECT system_identifier::text,pg_create_restore_point('ledger-before-next-day')::text,(SELECT oid::bigint FROM pg_database WHERE datname=current_database()) FROM pg_control_system()")
        .fetch_one(db).await.unwrap();
    fs::write(root.join("point"), serde_json::to_vec(&info).unwrap()).unwrap();
}

pub(super) fn recover(operator: &mut Command) {
    let Some(path) = env::var_os(SOCKET) else {
        return;
    };
    let mut connection = UnixStream::connect(path).unwrap();
    connection
        .set_read_timeout(Some(std::time::Duration::from_secs(90)))
        .unwrap();
    connection.write_all(b"R").unwrap();
    let mut reply = String::new();
    connection.take(8).read_to_string(&mut reply).unwrap();
    let port = reply.parse::<u16>().unwrap();
    assert_ne!(port, variable("PORT").unwrap().parse::<u16>().unwrap());
    operator
        .env("METRILARK__CONTROL_DB__PORT", port.to_string())
        .env(REPLAY, "yes");
}

pub(super) struct Control {
    pub admin: PgPool,
    _fresh: Option<Database>,
}

pub(super) async fn open() -> (Control, metrilark_metering::HourlyEvidenceRequest) {
    if env::var("METRILARK_TEST_ISOLATED_SELECTION").as_deref() == Ok("yes") {
        assert!(env::var_os(REPLAY).is_none());
        assert_eq!(env::var("METRILARK_TEST_STEP9_CASE").unwrap(), "selected");
        let name = variable("DATABASE").unwrap();
        assert!(name.starts_with("salt_rotator_billing_"));
        let admin = PgPoolOptions::new()
            .max_connections(4)
            .connect_with(
                PgConnectOptions::new_without_pgpass()
                    .host("127.0.0.1")
                    .port(5432)
                    .database(&name)
                    .username("postgres")
                    .password(&variable("PASSWORD").unwrap()),
            )
            .await
            .unwrap();
        let req = populated_hours(&admin).await;
        return (
            Control {
                admin,
                _fresh: None,
            },
            req,
        );
    }
    if env::var(REPLAY).as_deref() != Ok("yes") {
        let db = Database::new().await;
        let req = populated_hours(&db.admin).await;
        return (
            Control {
                admin: db.admin.clone(),
                _fresh: Some(db),
            },
            req,
        );
    }
    assert!(env::var_os(SOCKET).is_none());
    assert_eq!(env::var("METRILARK_TEST_STEP9_CASE").unwrap(), "selected");
    let name = fs::read_to_string("original-database").unwrap();
    assert!(name.starts_with("salt_rotator_billing_"));
    let (system, point, oid): (String, String, i64) =
        serde_json::from_slice(&fs::read("point").unwrap()).unwrap();
    let opts = PgConnectOptions::new_without_pgpass()
        .host("127.0.0.1")
        .port(variable("PORT").unwrap().parse().unwrap())
        .username("postgres")
        .password(&variable("PASSWORD").unwrap())
        .database(&name);
    let admin = PgPoolOptions::new()
        .max_connections(4)
        .connect_with(opts)
        .await
        .unwrap();
    let actual:(String,i64,bool)=sqlx::query_as("SELECT system_identifier::text,(SELECT oid::bigint FROM pg_database WHERE datname=current_database()),NOT pg_is_in_recovery() AND pg_last_wal_replay_lsn()>=$1::text::pg_lsn AND (SELECT timeline_id FROM pg_control_checkpoint())>1 FROM pg_control_system()")
        .bind(point).fetch_one(&admin).await.unwrap();
    assert_eq!(actual, (system, oid, true));
    // The baseline must have come from WAL. Seeding it again would hide
    // a wrong restore target or a missing archive segment.
    let rows: Vec<(DateTime<Utc>, i64)> = sqlx::query_as("SELECT hour_utc,units FROM usage_ledger")
        .fetch_all(&admin)
        .await
        .unwrap();
    assert_eq!(rows, [(fixture_hour(11), 12)]);
    let seal: DateTime<Utc> = sqlx::query_scalar("SELECT sealed_until FROM ledger_cursor")
        .fetch_one(&admin)
        .await
        .unwrap();
    assert_eq!(seal, fixture_hour(11));
    (
        Control {
            admin,
            _fresh: None,
        },
        super::hours_request(),
    )
}

pub(super) fn recovered() -> bool {
    env::var(REPLAY).as_deref() == Ok("yes")
}

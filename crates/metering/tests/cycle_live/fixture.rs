//! Journal + control-plane helpers for ledger cycle_live (3-03 S3 E3).
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::json;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool, Row};
use uuid::Uuid;

pub const FIXTURE_ORG: Uuid = Uuid::from_u128(0x7000_0000_0000_4000_8000_0000_0000_000a);
pub const FIXTURE_PROJECT: Uuid = Uuid::from_u128(0x8000_0000_0000_4000_8000_0000_0000_0001);
pub const FIXTURE_ENVIRONMENT: Uuid = Uuid::from_u128(0x9000_0000_0000_4000_8000_0000_0000_0001);

pub fn ledger_cycle_configured() -> bool {
    std::env::var("METRILARK_LEDGER_CYCLE_JOURNAL_PORT").is_ok()
        && std::env::var("METRILARK_LEDGER_CYCLE_JOURNAL_DATABASE").is_ok()
        && std::env::var("METRILARK_LEDGER_CYCLE_CONTROL_PORT").is_ok()
        && std::env::var("METRILARK_LEDGER_CYCLE_CONTROL_DATABASE").is_ok()
}

fn journal_options(role: &str) -> PgConnectOptions {
    let host =
        std::env::var("METRILARK_LEDGER_CYCLE_JOURNAL_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port: u16 = std::env::var("METRILARK_LEDGER_CYCLE_JOURNAL_PORT")
        .expect("METRILARK_LEDGER_CYCLE_JOURNAL_PORT")
        .parse()
        .expect("journal port");
    let database =
        std::env::var("METRILARK_LEDGER_CYCLE_JOURNAL_DATABASE").expect("journal database");
    PgConnectOptions::new()
        .host(&host)
        .port(port)
        .username(role)
        .password("unused-trust")
        .database(&database)
}

fn control_options(role: &str) -> PgConnectOptions {
    let host =
        std::env::var("METRILARK_LEDGER_CYCLE_CONTROL_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port: u16 = std::env::var("METRILARK_LEDGER_CYCLE_CONTROL_PORT")
        .expect("METRILARK_LEDGER_CYCLE_CONTROL_PORT")
        .parse()
        .expect("control port");
    let database =
        std::env::var("METRILARK_LEDGER_CYCLE_CONTROL_DATABASE").expect("control database");
    PgConnectOptions::new()
        .host(&host)
        .port(port)
        .username(role)
        .password("unused-trust")
        .database(&database)
}

pub async fn connect_journal(role: &str) -> PgConnection {
    PgConnection::connect_with(&journal_options(role))
        .await
        .unwrap_or_else(|e| panic!("connect journal {role}: {e}"))
}

pub async fn connect_control(role: &str) -> PgConnection {
    PgConnection::connect_with(&control_options(role))
        .await
        .unwrap_or_else(|e| panic!("connect control {role}: {e}"))
}

pub async fn journal_pool(role: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(4)
        .connect_with(journal_options(role))
        .await
        .unwrap_or_else(|e| panic!("journal pool {role}: {e}"))
}

pub async fn control_pool(role: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(4)
        .connect_with(control_options(role))
        .await
        .unwrap_or_else(|e| panic!("control pool {role}: {e}"))
}

/// A control pool whose sessions run in UTC+14 instead of the server's zone.
/// Set after connect: a startup TimeZone parameter would be overridden.
pub async fn control_pool_far_from_utc(role: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(1)
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::query("SET TIME ZONE 'Pacific/Kiritimati'")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_with(control_options(role))
        .await
        .unwrap_or_else(|e| panic!("control pool {role} far from UTC: {e}"))
}

pub async fn meta_origin(conn: &mut PgConnection) -> (Uuid, Uuid, i32) {
    let row = sqlx::query("SELECT dataset_id, activation_id, generation FROM journal.journal_meta")
        .fetch_one(&mut *conn)
        .await
        .expect("meta");
    (row.get(0), row.get(1), row.get(2))
}

/// Product `bootstrap_dataset` must leave a bottom `ledger_position` singleton.
pub async fn assert_ledger_position_bottom(admin: &mut PgConnection) {
    let (dataset_id, activation_id, epoch) = meta_origin(admin).await;
    let row = sqlx::query(
        "SELECT dataset_id, activation_id, epoch, txid::text, seq \
         FROM journal.ledger_position WHERE singleton",
    )
    .fetch_one(&mut *admin)
    .await
    .expect("ledger_position singleton from bootstrap");
    assert_eq!(row.get::<Uuid, _>(0), dataset_id);
    assert_eq!(row.get::<Uuid, _>(1), activation_id);
    assert_eq!(row.get::<i32, _>(2), epoch);
    assert!(row.get::<Option<String>, _>(3).is_none());
    assert!(row.get::<Option<i64>, _>(4).is_none());
}

pub async fn ensure_event_day_partition(admin: &mut PgConnection, day: NaiveDate) {
    let start = day.and_hms_opt(0, 0, 0).expect("midnight").and_utc();
    let end = (day + chrono::Duration::days(1))
        .and_hms_opt(0, 0, 0)
        .expect("next midnight")
        .and_utc();
    let leaf = format!("event_day_{}", day.format("%Y%m%d"));
    let sql = format!(
        "CREATE TABLE IF NOT EXISTS journal.{leaf} PARTITION OF journal.event \
         FOR VALUES FROM ('{start}') TO ('{end}')",
        start = start.format("%Y-%m-%d %H:%M:%S+00"),
        end = end.format("%Y-%m-%d %H:%M:%S+00"),
    );
    sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(&mut *admin)
        .await
        .unwrap_or_else(|e| panic!("event day partition {day}: {e}"));
}

fn event_payload(day_start: &str, occurred_ms: i64) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "name": "pageview",
        "occurred_at": occurred_ms,
        "project_tz": "UTC",
        "day_start": day_start,
        "config_version": 4,
        "redacted_rules": {},
        "redacted_keys": {},
        "removed_keys": [],
        "device_type": "desktop",
        "properties": {"plan": "pro"}
    }))
    .expect("payload")
}

pub async fn insert_event(
    admin: &mut PgConnection,
    label: &str,
    accepted_at: DateTime<Utc>,
    env_kind: i16,
    bill_class: i16,
) -> (u64, i64) {
    let mut event_id = format!("lg-{label}");
    while event_id.len() < 16 {
        event_id.push('0');
    }
    let event_id: String = event_id.chars().take(64).collect();
    let day = accepted_at.format("%Y-%m-%dT00:00:00Z").to_string();
    let payload = event_payload(&day, accepted_at.timestamp_millis());
    let record_bytes = i32::try_from(payload.len() + 120).expect("record_bytes");
    let row = sqlx::query(
        "INSERT INTO journal.event(\
            accepted_at, organization_id, project_id, environment_id, env_kind, source_class, \
            bill_class, event_id, generation, analytic_date, tariff_rules_version, schema_version, \
            cleaner_version, payload_format, batch_index, record_bytes, late, clock_skew, \
            has_business_key, payload\
         ) VALUES (\
            $1,$2,$3,$4,$5,1,$6,$7,1,($1 AT TIME ZONE 'UTC')::date,1,1,1,1,0,$8,false,false,false,$9\
         ) RETURNING txid::text, seq",
    )
    .bind(accepted_at)
    .bind(FIXTURE_ORG)
    .bind(FIXTURE_PROJECT)
    .bind(FIXTURE_ENVIRONMENT)
    .bind(env_kind)
    .bind(bill_class)
    .bind(event_id)
    .bind(record_bytes)
    .bind(payload)
    .fetch_one(&mut *admin)
    .await
    .expect("insert event");
    (row.get::<String, _>(0).parse().expect("txid"), row.get(1))
}

/// Advance journal_cursor J to a known processed head (admin-only fixture).
pub async fn set_journal_head(
    admin: &mut PgConnection,
    txid: u64,
    seq: i64,
    accepted_at: DateTime<Utc>,
    processed_until: DateTime<Utc>,
) {
    let (dataset_id, activation_id, epoch) = meta_origin(admin).await;
    sqlx::query(
        "UPDATE journal.journal_cursor SET dataset_id=$1, activation_id=$2, epoch=$3, \
         timestamp_state='known', certificate_kind='processed', closed_h=$4::xid8, \
         txid=$4::xid8, seq=$5, accepted_at=$6, processed_until=$7, prefix_receipt_id=NULL",
    )
    .bind(dataset_id)
    .bind(activation_id)
    .bind(epoch)
    .bind(txid.to_string())
    .bind(seq)
    .bind(accepted_at)
    .bind(processed_until)
    .execute(&mut *admin)
    .await
    .expect("set journal head");
}

pub async fn seed_control_tenant(admin: &mut PgConnection) {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM organization WHERE id=$1)")
        .bind(FIXTURE_ORG)
        .fetch_one(&mut *admin)
        .await
        .expect("org exists");
    if !exists {
        let user = Uuid::new_v4();
        // membership_owner_check is deferred: org+owner must land in one transaction.
        sqlx::query("BEGIN")
            .execute(&mut *admin)
            .await
            .expect("begin seed");
        let seed = async {
            sqlx::query("INSERT INTO public.\"user\"(id) VALUES ($1)")
                .bind(user)
                .execute(&mut *admin)
                .await?;
            sqlx::query(
                "INSERT INTO organization(id,name,created_by) VALUES ($1,'Ledger cycle',$2)",
            )
            .bind(FIXTURE_ORG)
            .bind(user)
            .execute(&mut *admin)
            .await?;
            sqlx::query(
                "INSERT INTO membership(organization_id,user_id,role) VALUES ($1,$2,'owner')",
            )
            .bind(FIXTURE_ORG)
            .bind(user)
            .execute(&mut *admin)
            .await?;
            sqlx::query(
                "INSERT INTO project(id,organization_id,name,timezone) VALUES ($1,$2,'Ledger','UTC')",
            )
            .bind(FIXTURE_PROJECT)
            .bind(FIXTURE_ORG)
            .execute(&mut *admin)
            .await?;
            sqlx::query(
                "INSERT INTO environment(id,project_id,kind,hostname_filter_enabled) \
                 VALUES ($1,$2,'production',true)",
            )
            .bind(FIXTURE_ENVIRONMENT)
            .bind(FIXTURE_PROJECT)
            .execute(&mut *admin)
            .await?;
            Ok::<(), sqlx::Error>(())
        }
        .await;
        match seed {
            Ok(()) => {
                sqlx::query("COMMIT")
                    .execute(&mut *admin)
                    .await
                    .expect("commit seed");
            }
            Err(error) => {
                let _ = sqlx::query("ROLLBACK").execute(&mut *admin).await;
                panic!("seed control tenant: {error}");
            }
        }
    }
    // usage_open FK → plan_version(organization_id, version); events use tariff=1.
    let has_plan: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM plan_version WHERE organization_id=$1 AND version=1)",
    )
    .bind(FIXTURE_ORG)
    .fetch_one(&mut *admin)
    .await
    .expect("plan_version exists");
    if !has_plan {
        sqlx::query(
            "INSERT INTO plan_version(\
                organization_id,version,effective_from,limits_effective_at,plan_id,\
                included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit\
             ) SELECT $1,1,date_trunc('hour', now() - interval '40 days'),\
                now() - interval '40 days', p.id, p.included_events, p.stop_point_pct,\
                p.trusted_stop_pct, p.tolerance, p.staging_limit \
             FROM plan p WHERE p.id='trial'",
        )
        .bind(FIXTURE_ORG)
        .execute(&mut *admin)
        .await
        .expect("seed plan_version v1");
    }
}

pub async fn reset_ledger_cursor(
    admin: &mut PgConnection,
    dataset_id: Uuid,
    activation_id: Uuid,
    epoch: i32,
    position: Option<(u64, i64)>,
    sealed_until: Option<DateTime<Utc>>,
) {
    sqlx::query("DELETE FROM usage_adjustment")
        .execute(&mut *admin)
        .await
        .ok();
    sqlx::query("DELETE FROM usage_open")
        .execute(&mut *admin)
        .await
        .ok();
    sqlx::query("DELETE FROM usage_ledger")
        .execute(&mut *admin)
        .await
        .ok();
    sqlx::query("DELETE FROM ledger_cursor")
        .execute(&mut *admin)
        .await
        .expect("clear cursor");
    let (txid, seq) = match position {
        Some((t, s)) => (Some(t as i64), Some(s)),
        None => (None, None),
    };
    sqlx::query(
        "INSERT INTO ledger_cursor(dataset_id,activation_id,epoch,txid,seq,sealed_until) \
         VALUES ($1,$2,$3,$4,$5,$6)",
    )
    .bind(dataset_id)
    .bind(activation_id)
    .bind(epoch)
    .bind(txid)
    .bind(seq)
    .bind(sealed_until)
    .execute(&mut *admin)
    .await
    .expect("insert ledger_cursor");
}

pub async fn usage_open_units(admin: &mut PgConnection) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT COALESCE(sum(units),0)::bigint FROM usage_open")
        .fetch_one(&mut *admin)
        .await
        .expect("usage_open sum")
}

pub async fn usage_late_units(admin: &mut PgConnection) -> i64 {
    sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(sum(units),0)::bigint FROM usage_adjustment WHERE kind='late'",
    )
    .fetch_one(&mut *admin)
    .await
    .expect("late sum")
}

pub async fn usage_ledger_units(admin: &mut PgConnection) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT COALESCE(sum(units),0)::bigint FROM usage_ledger")
        .fetch_one(&mut *admin)
        .await
        .expect("usage_ledger sum")
}

pub async fn ledger_cursor_position(admin: &mut PgConnection) -> (Option<i64>, Option<i64>, i32) {
    let row = sqlx::query("SELECT txid, seq, epoch FROM ledger_cursor")
        .fetch_one(&mut *admin)
        .await
        .expect("ledger_cursor");
    (row.get(0), row.get(1), row.get(2))
}

pub async fn mirror_position(admin: &mut PgConnection) -> (Option<String>, Option<i64>) {
    let row = sqlx::query("SELECT txid::text, seq FROM journal.ledger_position WHERE singleton")
        .fetch_one(&mut *admin)
        .await
        .expect("ledger_position");
    (row.get(0), row.get(1))
}

pub async fn mirror_history_count(admin: &mut PgConnection) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT count(*)::bigint FROM journal.ledger_position_history")
        .fetch_one(&mut *admin)
        .await
        .expect("history count")
}

pub async fn insert_stale_mirror_history(
    admin: &mut PgConnection,
    dataset_id: Uuid,
    activation_id: Uuid,
    epoch: i32,
    age: Duration,
) {
    let at = Utc::now() - age;
    sqlx::query(
        "INSERT INTO journal.ledger_position_history(dataset_id,activation_id,epoch,txid,seq,at) \
         VALUES ($1,$2,$3,NULL,NULL,$4)",
    )
    .bind(dataset_id)
    .bind(activation_id)
    .bind(epoch)
    .bind(at)
    .execute(&mut *admin)
    .await
    .expect("stale history");
}

pub fn require_ledger_cycle_env() {
    assert!(
        ledger_cycle_configured(),
        "cycle_live: METRILARK_LEDGER_CYCLE_* required when this ignored test runs (fail-closed; no silent skip)"
    );
}

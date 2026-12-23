//! 4-07 S9: the daily `ledger/` archive against a migrated control plane (as
//! `ledger_writer`) and the CI Garage `evidence` bucket
//! (`scripts/ci.sh --only integration`). Garage has no Object Lock: the
//! substitute policy writes plain objects; extension on a real lock is
//! NOT_TESTED until 6-01.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "billing_schema_live/fixture.rs"]
mod fixture;
#[allow(dead_code)]
#[path = "billing_schema_live/lifecycle.rs"]
mod lifecycle;
#[allow(dead_code)]
#[path = "lifecycle_fence_live/seed.rs"]
mod seed;

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Utc};
use fixture::Database;
use metrilark_core::config::{LedgerArchiveLockMode, LedgerArchiveSettings};
use metrilark_core::deploy::DeployEnv;
use metrilark_metering::archive::{
    ArchiveDayOutcome, ArchiveStore, LedgerArchiveWriter, done_key, object_key,
};
use metrilark_storage::ledger_archive::{S3LedgerArchive, lock_policy};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Executor, PgPool};
use std::sync::Arc;
use uuid::Uuid;

fn garage_settings() -> LedgerArchiveSettings {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let mut settings = LedgerArchiveSettings {
        enabled: true,
        endpoint: format!("http://127.0.0.1:{}", var("METRILARK_DEV_S3_PORT")),
        bucket: "evidence".into(),
        region: "garage".into(),
        lock_mode: LedgerArchiveLockMode::Substitute,
        ..LedgerArchiveSettings::default()
    };
    settings.access_key_id.value = Some(var("METRILARK_DEV_S3_ACCESS_KEY_ID").into());
    settings.secret_access_key.value = Some(var("METRILARK_DEV_S3_SECRET_KEY").into());
    settings
}

async fn ledger_writer(admin: &PgPool) -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .after_connect(|connection, _| {
            Box::pin(async move {
                connection
                    .execute("SET SESSION AUTHORIZATION ledger_writer")
                    .await
                    .map(|_| ())
            })
        })
        .connect_with((*admin.connect_options()).clone())
        .await
        .expect("ledger_writer pool")
}

/// The bucket is shared between runs: a random day keeps their keys apart.
fn random_day() -> NaiveDate {
    let offset = i64::try_from(Uuid::new_v4().as_u128() % 20_000).expect("offset");
    NaiveDate::from_ymd_opt(1950, 1, 1).expect("epoch") + Duration::days(offset)
}

/// One organization with a trial plan and a production environment; two
/// sealed hours of `day`, one late adjustment created that day, and the
/// ledger cursor sealed through the day's last hour.
async fn seed_day(db: &PgPool, day: NaiveDate) {
    let org = lifecycle::organization(db).await;
    sqlx::query(
        "UPDATE public.organization SET trial_started_at=date_trunc('hour',now()) WHERE id=$1",
    )
    .bind(org.id)
    .execute(db)
    .await
    .expect("trial plan");
    let project = seed::project(db, org, "Archive").await;
    let start = day.and_time(NaiveTime::MIN).and_utc();
    for (hour, units) in [(3, 40_i64), (17, 2)] {
        sqlx::query(
            "INSERT INTO public.usage_ledger (organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,units) \
             SELECT $1,e.id,'production','public_browser','billable',1,$2,$3 FROM public.environment e WHERE e.project_id=$4",
        )
        .bind(org.id)
        .bind(start + Duration::hours(hour))
        .bind(units)
        .bind(project)
        .execute(db)
        .await
        .expect("sealed hour");
    }
    sqlx::query(
        "INSERT INTO public.usage_adjustment (organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,window_start,units,kind,reason,actor,ref,created_at) \
         SELECT $1,e.id,'production','public_browser','billable',1,$2,$2,5,'late','late_event','ledger','{}'::jsonb,$3 FROM public.environment e WHERE e.project_id=$4",
    )
    .bind(org.id)
    .bind(start + Duration::hours(3))
    .bind(start + Duration::hours(20))
    .bind(project)
    .execute(db)
    .await
    .expect("adjustment");
    for sql in [
        "UPDATE public.ledger_cursor SET ordinary_rebase_operation_id=NULL WHERE epoch>=0",
        "DELETE FROM public.ledger_rebase_operation",
        "DELETE FROM public.ledger_cursor",
    ] {
        sqlx::query(sql).execute(db).await.expect(sql);
    }
    sqlx::query(
        "INSERT INTO public.ledger_cursor (dataset_id,activation_id,epoch,txid,seq,sealed_until) VALUES (gen_random_uuid(),gen_random_uuid(),1,1,1,$1)",
    )
    .bind(start + Duration::hours(23))
    .execute(db)
    .await
    .expect("ledger cursor");
}

/// The sealed hours as `ledger_archive_load` reads them.
async fn sealed_hours(db: &PgPool, day: NaiveDate) -> Vec<Value> {
    let start = day.and_time(NaiveTime::MIN).and_utc();
    let rows: Vec<(Uuid, Uuid, i32, DateTime<Utc>, i64)> = sqlx::query_as(
        "SELECT organization_id,environment_id,tariff_rules_version,hour_utc,units FROM public.usage_ledger WHERE hour_utc>=$1 AND hour_utc<$2 ORDER BY hour_utc",
    )
    .bind(start)
    .bind(start + Duration::days(1))
    .fetch_all(db)
    .await
    .expect("sealed hours");
    rows.into_iter()
        .map(|(organization, environment, tariff, hour, units)| {
            json!({
                "organization_id": organization, "environment_id": environment,
                "env_kind": "production", "source_class": "public_browser", "bill_class": "billable",
                "tariff_rules_version": tariff, "hour_utc": hour, "units": units,
            })
        })
        .collect()
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL and Garage; scripts/ci.sh --only integration"]
async fn ledger_archive_daily_object_matches_sealed_hours() {
    let database = Database::new().await;
    let db = &database.admin;
    let day = random_day();
    seed_day(db, day).await;
    let settings = garage_settings();
    let store: Arc<dyn ArchiveStore> =
        Arc::new(S3LedgerArchive::from_config(&settings, Some(DeployEnv::Test)).expect("garage"));
    let writer = LedgerArchiveWriter::new(
        ledger_writer(db).await,
        store.clone(),
        lock_policy(&settings),
    );
    let now = (day + Duration::days(1)).and_time(NaiveTime::MIN).and_utc() + Duration::hours(9);

    let days = writer.run_due(now).await.expect("archive");
    let ours = days
        .iter()
        .find(|(written, _)| *written == day)
        .expect("day archived");
    assert_eq!(
        ours.1,
        ArchiveDayOutcome::Written {
            usage_rows: 2,
            adjustment_rows: 1
        }
    );

    let object = store
        .get(&object_key(day))
        .await
        .expect("get")
        .expect("object");
    let parsed: Value = serde_json::from_slice(&object).expect("object json");
    assert_eq!(parsed["usage"], Value::Array(sealed_hours(db, day).await));
    let adjustment = &parsed["adjustments"][0];
    assert_eq!(
        (adjustment["kind"].clone(), adjustment["units"].clone()),
        (json!("late"), json!(5))
    );
    assert!(adjustment.get("reason").is_none() && adjustment.get("ref").is_none());

    let done = store.get(&done_key(day)).await.expect("get").expect("done");
    let done: Value = serde_json::from_slice(&done).expect("done json");
    let sha256: String = Sha256::digest(&object)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(done["sha256"], json!(sha256));

    // Every day of the window has its `.done` now: a repeat writes nothing.
    assert!(
        writer
            .run_due(now)
            .await
            .expect("repeat")
            .iter()
            .all(|(written, _)| *written != day)
    );
}

//! 4-04 S2: billing schema on a live migrated control plane
//! (`scripts/ci.sh --only integration`); S4: the lifecycle bodies of billing
//! (`resumed`, `schedule`).
//!
//! Rows are written as `cp_api` (`SET LOCAL ROLE`) so the checks also go
//! through the grants the API will use; the pause row is the operator's.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod fixture;
mod lifecycle;
mod resumed;
mod schedule;

use fixture::Database;
use sqlx::{PgPool, Postgres, Transaction};
use std::path::Path;
use uuid::Uuid;

const MODEL: &str = "../../docs/architecture/data-model.md";
const CHECK_VIOLATION: &str = "23514";
const UNIQUE_VIOLATION: &str = "23505";

/// `(name, type, nullable)` in model notation (`timestamptz`, `NULL`).
type Column = (String, String, bool);

fn model_columns(table: &str) -> Vec<Column> {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(MODEL))
        .expect("data-model.md");
    let prefix = format!("- Колонки `{table}` (");
    let line = text
        .lines()
        .find(|line| line.starts_with(&prefix))
        .unwrap_or_else(|| panic!("model has no column list for {table}"));
    let (_, list) = line.split_once("): ").expect("column list after the colon");
    list.trim_end_matches('.')
        .split(", ")
        .map(|item| {
            let mut words = item.split_whitespace();
            let name = words.next().expect("column name").trim_matches('`');
            let kind = words.next().expect("column type");
            let nullable = words.any(|word| word == "NULL");
            (name.to_owned(), kind.to_owned(), nullable)
        })
        .collect()
}

async fn schema_columns(db: &PgPool, table: &str) -> Vec<Column> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT column_name::text, data_type::text, is_nullable::text FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = $1 ORDER BY ordinal_position",
    )
    .bind(table)
    .fetch_all(db)
    .await
    .expect("columns");
    rows.into_iter()
        .map(|(name, kind, nullable)| {
            let kind = match kind.as_str() {
                "timestamp with time zone" => "timestamptz".to_owned(),
                _ => kind,
            };
            (name, kind, nullable == "YES")
        })
        .collect()
}

async fn seed_organization(db: &PgPool) -> Uuid {
    let mut tx = db.begin().await.expect("seed tx");
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,'Billing') RETURNING id",
    )
    .bind(format!("billing-{}@example.test", Uuid::new_v4().simple()))
    .fetch_one(&mut *tx)
    .await
    .expect("user");
    let organization: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name,created_by,trial_eligible) VALUES ('Billing',$1,true) RETURNING id",
    )
    .bind(user)
    .fetch_one(&mut *tx)
    .await
    .expect("organization");
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(organization)
    .bind(user)
    .execute(&mut *tx)
    .await
    .expect("owner");
    tx.commit().await.expect("seed commit");
    organization
}

async fn as_api(db: &PgPool) -> Transaction<'static, Postgres> {
    let mut tx = db.begin().await.expect("tx");
    sqlx::query("SET LOCAL ROLE cp_api")
        .execute(&mut *tx)
        .await
        .expect("cp_api");
    tx
}

/// Inserts one checkout as `cp_api`; `Err` carries `(sqlstate, constraint)`.
async fn insert_checkout(
    db: &PgPool,
    organization: Uuid,
    state: &str,
    url: Option<&str>,
) -> Result<Uuid, (String, String)> {
    let mut tx = as_api(db).await;
    let inserted = sqlx::query_scalar(
        "INSERT INTO public.checkout (organization_id,plan_id,state,provider,provider_session_ref,url,error_code,expires_at,terminal_at) \
         VALUES ($1,'paid_1m',$2,'fake','cs_ref',$3, \
                 CASE WHEN $2 = 'failed' THEN 'payment_failed' END, \
                 now() + interval '1 hour', CASE WHEN $2 <> 'pending' THEN now() END) RETURNING id",
    )
    .bind(organization)
    .bind(state)
    .bind(url)
    .fetch_one(&mut *tx)
    .await;
    match inserted {
        Ok(id) => {
            tx.commit().await.expect("commit");
            Ok(id)
        }
        Err(error) => Err(violation(error)),
    }
}

fn violation(error: sqlx::Error) -> (String, String) {
    let database = error.as_database_error().expect("database error");
    (
        database.code().expect("sqlstate").into_owned(),
        database.constraint().unwrap_or_default().to_owned(),
    )
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn billing_schema_columns_match_model() {
    let database = Database::new().await;
    for table in ["checkout", "provider_outbox"] {
        let model = model_columns(table);
        assert!(!model.is_empty(), "{table}: empty model list");
        assert_eq!(
            schema_columns(&database.admin, table).await,
            model,
            "{table}: migration columns differ from the data-model list"
        );
    }
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn checkout_url_null_outside_pending_by_check() {
    let database = Database::new().await;
    let db = &database.admin;
    let url = Some("http://127.0.0.1:1/checkout/cs_ref");
    for state in ["completed", "failed", "expired"] {
        let organization = seed_organization(db).await;
        assert_eq!(
            insert_checkout(db, organization, state, url).await,
            Err((CHECK_VIOLATION.into(), "checkout_url_only_pending".into())),
            "{state} with a URL"
        );
        insert_checkout(db, organization, state, None)
            .await
            .unwrap_or_else(|error| panic!("{state} without a URL: {error:?}"));
    }
    // Leaving pending without clearing the URL is refused as well.
    let organization = seed_organization(db).await;
    let pending = insert_checkout(db, organization, "pending", url)
        .await
        .expect("pending keeps its URL");
    let mut tx = as_api(db).await;
    let kept =
        sqlx::query("UPDATE public.checkout SET state='completed', terminal_at=now() WHERE id=$1")
            .bind(pending)
            .execute(&mut *tx)
            .await
            .expect_err("completed with the URL kept");
    assert_eq!(
        violation(kept),
        (CHECK_VIOLATION.into(), "checkout_url_only_pending".into())
    );
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn checkout_one_pending_per_org() {
    let database = Database::new().await;
    let db = &database.admin;
    let organization = seed_organization(db).await;
    let first = insert_checkout(db, organization, "pending", None)
        .await
        .expect("first pending");
    assert_eq!(
        insert_checkout(db, organization, "pending", None).await,
        Err((
            UNIQUE_VIOLATION.into(),
            "checkout_one_pending_per_org".into()
        )),
    );
    let other = seed_organization(db).await;
    insert_checkout(db, other, "pending", None)
        .await
        .expect("another organization has its own pending");
    let mut tx = as_api(db).await;
    sqlx::query("UPDATE public.checkout SET state='expired', terminal_at=now() WHERE id=$1")
        .bind(first)
        .execute(&mut *tx)
        .await
        .expect("expire the first");
    tx.commit().await.expect("commit");
    insert_checkout(db, organization, "pending", None)
        .await
        .expect("a new pending after the old one expired");
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn maintenance_pause_accepts_billing_write() {
    let database = Database::new().await;
    let db = &database.admin;
    sqlx::query("INSERT INTO public.maintenance_pause (job,reason) VALUES ('billing_write','restore step 1')")
        .execute(db)
        .await
        .expect("billing_write is a pause job");
    let mut tx = as_api(db).await;
    let seen: Option<String> =
        sqlx::query_scalar("SELECT job FROM public.maintenance_pause WHERE job='billing_write'")
            .fetch_optional(&mut *tx)
            .await
            .expect("cp_api reads the pause");
    assert_eq!(seen.as_deref(), Some("billing_write"));
    drop(tx);
    let unknown = sqlx::query(
        "INSERT INTO public.maintenance_pause (job,reason) VALUES ('billing_writes','typo')",
    )
    .execute(db)
    .await
    .expect_err("unknown job");
    assert_eq!(
        violation(unknown),
        (CHECK_VIOLATION.into(), "maintenance_pause_job_check".into())
    );
}

//! The CP seed adapter calls the installed function under cp_ingest, and
//! its longer scan timeout belongs only to the read-only seed transaction.
use super::fixture::{Tenant, control_options};
use metrilark_ingestion::budget_sampler::seed::{
    Closed, Cursor, Origin, PgSeedControlPlane, Position, SeedControlPlane,
};
use sqlx::Row as _;
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/ingest_real_path.py"]
async fn actual_cp_ingest_quota_seed_uses_a_local_timeout_and_one_snapshot() {
    let tenant = Tenant::new().await;
    let organization: Uuid =
        sqlx::query_scalar("SELECT organization_id FROM public.project WHERE id=$1")
            .bind(tenant.project)
            .fetch_one(&tenant.admin)
            .await
            .expect("tenant organization");
    let origin = Origin {
        dataset_id: Uuid::new_v4(),
        activation_id: Uuid::new_v4(),
        epoch: 1,
    };
    let absent: i64 = sqlx::query_scalar("SELECT count(*) FROM public.ledger_cursor")
        .fetch_one(&tenant.admin)
        .await
        .expect("cursor count");
    assert_eq!(
        absent, 0,
        "the disposable CP fixture starts without a ledger consumer"
    );
    sqlx::query("INSERT INTO public.ledger_cursor (dataset_id,activation_id,epoch,txid,seq) VALUES ($1,$2,1,100,100)")
        .bind(origin.dataset_id).bind(origin.activation_id).execute(&tenant.admin).await.expect("verified CP source fixture");
    sqlx::query("INSERT INTO public.usage_open (organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,units) SELECT $1,$2,'production','trusted_server','billable',max(version),date_trunc('hour',clock_timestamp(),'UTC'),7 FROM public.plan_version WHERE organization_id=$1")
        .bind(organization).bind(tenant.environment).execute(&tenant.admin).await.expect("real ledger window input");
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(control_options("cp_ingest"))
        .await
        .expect("actual cp_ingest LOGIN");
    let mut adapter = PgSeedControlPlane::new(pool.clone());
    adapter.ready().await.expect("CP ready");
    assert_eq!(
        adapter.session_contract().await.expect("role defaults"),
        ("cp_ingest".into(), "1s".into(), "off".into())
    );
    let cursor = Cursor {
        origin,
        position: Some(Position {
            txid: 100,
            seq: 100,
        }),
    };
    adapter
        .start(cursor)
        .await
        .expect("actual public.quota_seed");
    assert_eq!(
        adapter.session_contract().await.expect("local timeout"),
        ("cp_ingest".into(), "30s".into(), "on".into())
    );
    // The cursor's snapshot remains held while an independent owner commits.
    sqlx::query("UPDATE public.usage_open SET units=99 WHERE organization_id=$1")
        .bind(organization)
        .execute(&tenant.admin)
        .await
        .expect("later CP state");
    let mut rows = Vec::new();
    while let Some(row) = adapter.next().await.expect("seed page") {
        rows.push(row);
    }
    let row = rows
        .iter()
        .find(|row| row.quota.key.organization_id == organization)
        .expect("mapped project row");
    assert_eq!(row.quota.key.project_id, tenant.project);
    assert_eq!(row.environment_id, tenant.environment);
    assert_eq!(
        (
            row.quota.key.env_kind,
            row.quota.key.source_class,
            row.quota.key.bill_class,
            row.quota.count
        ),
        (1, 2, 1, 7)
    );
    assert_eq!(
        adapter
            .session_contract()
            .await
            .expect("timeout restored after COMMIT"),
        ("cp_ingest".into(), "1s".into(), "off".into())
    );
    let read = sqlx::query("SELECT units FROM public.usage_open WHERE organization_id=$1")
        .bind(organization)
        .fetch_one(&tenant.admin)
        .await
        .expect("new CP state");
    assert_eq!(read.get::<i64, _>(0), 99);
    sqlx::query("DELETE FROM public.usage_open WHERE organization_id=$1")
        .bind(organization)
        .execute(&tenant.admin)
        .await
        .expect("fixture usage cleanup");
    drop(adapter);
    sqlx::query("UPDATE public.ledger_cursor SET txid=NULL,seq=NULL")
        .execute(&tenant.admin)
        .await
        .expect("explicitly proven empty ledger cursor");
    let bottom = Cursor {
        origin,
        position: None,
    };
    let mut empty = PgSeedControlPlane::new(pool.clone());
    empty.ready().await.expect("new seed operation CP session");
    empty
        .start(bottom)
        .await
        .expect("paired NULL with verified origin");
    assert!(empty.next().await.expect("proven zero seed rows").is_none());
    assert_eq!(
        empty
            .session_contract()
            .await
            .expect("empty COMMIT resets timeout"),
        ("cp_ingest".into(), "1s".into(), "off".into())
    );
    drop(empty);
    let mut foreign = PgSeedControlPlane::new(pool.clone());
    foreign.ready().await.expect("foreign operation session");
    let wrong = Cursor {
        origin: Origin {
            activation_id: Uuid::new_v4(),
            ..origin
        },
        position: None,
    };
    assert_eq!(
        foreign
            .start(wrong)
            .await
            .expect_err("numeric bottom does not bind a foreign origin"),
        Closed::FinalReceipt
    );
    drop(foreign);
    sqlx::query("DELETE FROM public.ledger_cursor")
        .execute(&tenant.admin)
        .await
        .expect("fixture cursor cleanup");
    let mut absent = PgSeedControlPlane::new(pool);
    absent.ready().await.expect("absent operation session");
    assert_eq!(
        absent
            .start(bottom)
            .await
            .expect_err("a seed without a ledger cursor is closed"),
        Closed::LedgerCursorMissing
    );
}

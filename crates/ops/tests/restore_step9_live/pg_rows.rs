//! Control-plane fixture writes with bound parameters. They live apart from
//! the files that also read the analytics store: `ch_template_lint.py` bans
//! `.bind(` in any file that names that store, because there a bind would
//! be spliced into the query text on the client.
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_storage::lifecycle_copy::RegistryEntry;
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// Rewrites one audit row and returns how many rows changed.
pub(crate) async fn replace_event_details(db: &PgPool, event: Uuid, details: &Value) -> u64 {
    sqlx::query("UPDATE operator_event SET details=$1 WHERE id=$2")
        .bind(details)
        .bind(event)
        .execute(db)
        .await
        .unwrap()
        .rows_affected()
}

pub(crate) async fn restore_step_results(db: &PgPool, step: &str) -> Vec<Value> {
    sqlx::query_scalar("SELECT details->'result' FROM operator_event WHERE action='restore.run' AND details->>'step'=$1 ORDER BY id")
        .bind(step).fetch_all(db).await.unwrap()
}

pub(crate) async fn passed_salt_check_at(db: &PgPool, since: DateTime<Utc>) -> DateTime<Utc> {
    sqlx::query_scalar("SELECT at FROM operator_event WHERE action='restore.run' AND details->>'step'='3a' AND details->'result'->>'passed'='true' AND at>=$1")
        .bind(since).fetch_one(db).await.unwrap()
}

pub(crate) async fn set_floor_dates(db: &PgPool, floor: NaiveDate) {
    sqlx::query("UPDATE project SET raw_floor_date=$1,agg_floor_date=$1")
        .bind(floor)
        .execute(db)
        .await
        .unwrap();
}

pub(crate) async fn insert_project(db: &PgPool, project: Uuid, organization: Uuid) {
    sqlx::query(
        "INSERT INTO project(id,organization_id,name,timezone) VALUES($1,$2,'Control','UTC')",
    )
    .bind(project)
    .bind(organization)
    .execute(db)
    .await
    .unwrap();
}

pub(crate) async fn insert_production_environment(db: &PgPool, environment: Uuid, project: Uuid) {
    sqlx::query("INSERT INTO environment(id,project_id,kind,hostname_filter_enabled) VALUES($1,$2,'production',true)")
        .bind(environment).bind(project).execute(db).await.unwrap();
}

pub(crate) async fn insert_staging_environment(db: &PgPool, environment: Uuid, project: Uuid) {
    sqlx::query("INSERT INTO environment(id,project_id,kind,hostname_filter_enabled) VALUES($1,$2,'staging',true)")
        .bind(environment).bind(project).execute(db).await.unwrap();
}

/// Four billable browser units in the open hour.
pub(crate) async fn insert_open_usage(
    db: &PgPool,
    organization: Uuid,
    environment: Uuid,
    hour: DateTime<Utc>,
) {
    sqlx::query(
        "INSERT INTO usage_open VALUES($1,$2,'production','public_browser','billable',1,$3,4)",
    )
    .bind(organization)
    .bind(environment)
    .bind(hour)
    .execute(db)
    .await
    .unwrap();
}

/// Five billable browser units in a sealed hour.
pub(crate) async fn insert_ledger_usage(
    db: &PgPool,
    organization: Uuid,
    environment: Uuid,
    hour: DateTime<Utc>,
) {
    sqlx::query("INSERT INTO usage_ledger VALUES($1,$2,'production','public_browser','billable',1,$3,5,now())")
        .bind(organization).bind(environment).bind(hour).execute(db).await.unwrap();
}

pub(crate) async fn set_ledger_units(db: &PgPool, hour: DateTime<Utc>, units: i64) {
    sqlx::query("UPDATE usage_ledger SET units=$2 WHERE hour_utc=$1")
        .bind(hour)
        .bind(units)
        .execute(db)
        .await
        .unwrap();
}

/// A twenty-minute gap with the new-epoch reason.
pub(crate) async fn insert_data_gap(
    db: &PgPool,
    project: Uuid,
    environment: Uuid,
    from: DateTime<Utc>,
) {
    sqlx::query("INSERT INTO data_gaps(project_id, environment_id, from_ts, to_ts, reason) VALUES($1,$2,$3,$4,'journal_new_epoch')")
        .bind(project).bind(environment).bind(from).bind(from + chrono::Duration::minutes(20)).execute(db).await.unwrap();
}

/// An organization with one owner and no projects.
pub(crate) async fn insert_empty_organization(db: &PgPool, organization: Uuid) {
    let mut tx = db.begin().await.unwrap();
    let user = Uuid::new_v4();
    sqlx::query("INSERT INTO public.\"user\"(id) VALUES($1)")
        .bind(user)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO organization(id,name,created_by) VALUES($1,'Unused',$2)")
        .bind(organization)
        .bind(user)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO membership(organization_id,user_id,role) VALUES($1,$2,'owner')")
        .bind(organization)
        .bind(user)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

pub(crate) async fn registry_entry_exists(db: &PgPool, entry: &RegistryEntry) -> bool {
    sqlx::query_scalar("SELECT EXISTS(SELECT FROM deletion_registry WHERE registry_seq=$1 AND id=$2 AND kind=$3 AND organization_id=$4 AND project_id=$5 AND up_to_generation=$6 AND fenced_at=$7)")
        .bind(entry.registry_seq).bind(entry.id).bind(&entry.kind)
        .bind(entry.organization_id).bind(entry.project_id).bind(entry.up_to_generation)
        .bind(entry.fenced_at).fetch_one(db).await.unwrap()
}

/// Swaps the result of the one step 15 audit row equal to `old`.
pub(crate) async fn replace_step15_result(db: &PgPool, old: &Value, new: &Value) -> u64 {
    sqlx::query("UPDATE operator_event SET details=jsonb_set(details,'{result}',$1::jsonb) WHERE action='restore.run' AND details->>'step'='15' AND details->'result'=$2::jsonb")
        .bind(new).bind(old).execute(db).await.unwrap().rows_affected()
}

/// The owner of an organization named `Unused` that has no projects.
pub(crate) async fn unused_organization_owner(conn: &mut PgConnection, organization: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT created_by FROM organization WHERE id=$1 AND name='Unused' AND NOT EXISTS (SELECT FROM project WHERE organization_id=$1)")
        .bind(organization).fetch_one(conn).await.unwrap()
}

pub(crate) async fn delete_owner_membership(
    conn: &mut PgConnection,
    organization: Uuid,
    user: Uuid,
) -> u64 {
    sqlx::query("DELETE FROM membership WHERE organization_id=$1 AND user_id=$2 AND role='owner'")
        .bind(organization)
        .bind(user)
        .execute(conn)
        .await
        .unwrap()
        .rows_affected()
}

pub(crate) async fn insert_owner_membership(
    conn: &mut PgConnection,
    organization: Uuid,
    user: Uuid,
) {
    sqlx::query("INSERT INTO membership(organization_id,user_id,role) VALUES($1,$2,'owner')")
        .bind(organization)
        .bind(user)
        .execute(conn)
        .await
        .unwrap();
}

pub(crate) async fn change_organization_id(conn: &mut PgConnection, from: Uuid, to: Uuid) -> u64 {
    sqlx::query("UPDATE organization SET id=$2 WHERE id=$1")
        .bind(from)
        .bind(to)
        .execute(conn)
        .await
        .unwrap()
        .rows_affected()
}

pub(crate) async fn delete_organization(conn: &mut PgConnection, organization: Uuid) {
    sqlx::query("DELETE FROM organization WHERE id=$1")
        .bind(organization)
        .execute(conn)
        .await
        .unwrap();
}

pub(crate) async fn insert_unused_organization(
    conn: &mut PgConnection,
    organization: Uuid,
    user: Uuid,
) {
    sqlx::query("INSERT INTO organization(id,name,created_by) VALUES($1,'Unused',$2)")
        .bind(organization)
        .bind(user)
        .execute(conn)
        .await
        .unwrap();
}

/// Moves the first-epoch sealed boundary by whole hours.
pub(crate) async fn shift_sealed_until(db: &PgPool, hours: i32) -> u64 {
    sqlx::query("UPDATE public.ledger_cursor SET sealed_until=sealed_until+$1::integer*interval '1 hour' WHERE epoch=1")
        .bind(hours).execute(db).await.unwrap().rows_affected()
}

/// Moves `delta` units from the `from` hour to the `to` hour, keeping the total.
pub(crate) async fn move_ledger_units(
    db: &PgPool,
    to: DateTime<Utc>,
    from: DateTime<Utc>,
    delta: i64,
) -> u64 {
    sqlx::query("UPDATE usage_ledger SET units=units+CASE WHEN hour_utc=$1 THEN $3 ELSE -$3 END WHERE hour_utc IN ($1,$2)")
        .bind(to).bind(from).bind(delta)
        .execute(db).await.unwrap().rows_affected()
}

/// The same twenty-minute gap as [`insert_data_gap`], returning its id.
pub(crate) async fn insert_data_gap_id(
    db: &PgPool,
    project: Uuid,
    environment: Uuid,
    from: DateTime<Utc>,
) -> Uuid {
    sqlx::query_scalar("INSERT INTO data_gaps(project_id, environment_id, from_ts, to_ts, reason) VALUES($1,$2,$3,$4,'journal_new_epoch') RETURNING id")
        .bind(project).bind(environment).bind(from).bind(from + chrono::Duration::minutes(20))
        .fetch_one(db).await.unwrap()
}

pub(crate) async fn delete_data_gap(db: &PgPool, gap: Uuid) -> u64 {
    sqlx::query("DELETE FROM data_gaps WHERE id=$1")
        .bind(gap)
        .execute(db)
        .await
        .unwrap()
        .rows_affected()
}

/// Deletes one exact audit row, only in the named database.
pub(crate) async fn delete_exact_event(
    conn: &mut PgConnection,
    database: &str,
    event: Uuid,
    details: &Value,
) -> u64 {
    sqlx::query(
        "DELETE FROM public.operator_event WHERE current_database()::text=$1 AND id=$2 AND action='restore.run' AND details=$3"
    ).bind(database).bind(event).bind(details)
        .execute(conn).await.unwrap().rows_affected()
}

/// One visit with two pageviews; `dim_hash` comes from the caller.
pub(crate) async fn insert_frozen_digest(
    db: &PgPool,
    project: Uuid,
    environment: Uuid,
    day: NaiveDate,
    dim_hash: &[u8],
) {
    sqlx::query("INSERT INTO frozen_day_digest(project_id,environment_id,analytic_date,metrics_v,visitors,visits,pageviews,events,dim_hash)
                 VALUES($1,$2,$3,1,1,1,2,1,$4)")
        .bind(project).bind(environment).bind(day)
        .bind(dim_hash).execute(db).await.unwrap();
}

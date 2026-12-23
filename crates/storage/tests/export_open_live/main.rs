//! 4-06 S2: the ready `export_open` body and the export column grants of
//! findings A-1 and D-6 on a live migrated control plane
//! (`scripts/ci.sh --only integration`).
//!
//! Rows are seeded by the fixture superuser; every call and grant probe runs
//! under `SET LOCAL SESSION AUTHORIZATION`, so `session_user` is the role the
//! function guard and the column ACL see.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../billing_schema_live/fixture.rs"]
mod fixture;

use fixture::Database;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgPool, Postgres, Transaction};
use uuid::Uuid;

const OPEN: &str = "SELECT public.export_open($1,$2) AS identity";
const INSUFFICIENT_PRIVILEGE: &str = "42501";
const NOT_FOUND: (&str, &str) = ("P0002", "export not found");
const NOT_READY: (&str, &str) = ("MLK05", "export_not_ready");
const EXPIRED: (&str, &str) = ("MLK05", "export_expired");
/// Every product role but `cp_api`: none of them may open an export key.
const FOREIGN_ROLES: [&str; 9] = [
    "cp_janitor",
    "cp_operator_cli",
    "cp_readonly",
    "cp_ingest",
    "cp_collector",
    "salt_rotator",
    "ledger_writer",
    "cp_deletion_runner",
    "cp_failover",
];

async fn session_as(db: &PgPool, role: &str) -> Transaction<'static, Postgres> {
    assert!(role.chars().all(|c| c.is_ascii_lowercase() || c == '_'));
    let mut tx = db.begin().await.expect("tx");
    sqlx::raw_sql(AssertSqlSafe(format!(
        "SET LOCAL SESSION AUTHORIZATION {role}"
    )))
    .execute(&mut *tx)
    .await
    .expect("session authorization");
    tx
}

fn failure(error: &sqlx::Error) -> (String, String) {
    let database = error.as_database_error().expect("database error");
    (
        database.code().expect("sqlstate").into_owned(),
        database.message().to_owned(),
    )
}

struct Tenant {
    organization: Uuid,
    project: Uuid,
    owner: Uuid,
}

struct Seed<'a> {
    db: &'a PgPool,
    next_hold: i64,
}

impl<'a> Seed<'a> {
    fn new(db: &'a PgPool) -> Self {
        Self { db, next_hold: 1 }
    }

    async fn user(&self, label: &str) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,$2) RETURNING id",
        )
        .bind(format!(
            "export-{label}-{}@example.test",
            Uuid::new_v4().simple()
        ))
        .bind(label)
        .fetch_one(self.db)
        .await
        .expect("user")
    }

    async fn tenant(&self) -> Tenant {
        let owner = self.user("owner").await;
        // The deferred owner check needs the owner row in the same transaction.
        let mut tx = self.db.begin().await.expect("tenant tx");
        let organization: Uuid = sqlx::query_scalar(
            "INSERT INTO public.organization (name,created_by,trial_eligible) VALUES ('Exports',$1,true) RETURNING id",
        )
        .bind(owner)
        .fetch_one(&mut *tx)
        .await
        .expect("organization");
        sqlx::query(
            "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
        )
        .bind(organization)
        .bind(owner)
        .execute(&mut *tx)
        .await
        .expect("owner");
        tx.commit().await.expect("tenant commit");
        let project: Uuid = sqlx::query_scalar(
            "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Site','UTC') RETURNING id",
        )
        .bind(organization)
        .fetch_one(self.db)
        .await
        .expect("project");
        Tenant {
            organization,
            project,
            owner,
        }
    }

    async fn join(&self, organization: Uuid, user: Uuid, role: &str) {
        sqlx::query(
            "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,$3)",
        )
        .bind(organization)
        .bind(user)
        .bind(role)
        .execute(self.db)
        .await
        .expect("membership");
    }

    async fn member(&self, tenant: &Tenant, role: &str) -> Uuid {
        let user = self.user(role).await;
        self.join(tenant.organization, user, role).await;
        user
    }

    /// An export row; `key` is NULL for rows that never got (or lost) one and
    /// `expires_in` is seconds from now (negative: already past).
    async fn export(
        &self,
        tenant: &Tenant,
        creator: Uuid,
        state: &str,
        request: Value,
        key: Option<&[u8]>,
        expires_in: Option<i64>,
    ) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO public.export (organization_id,project_id,generation,requested_by,state,request,enc_identity,expires_at) \
             VALUES ($1,$2,1,$3,$4,$5,$6,now() + $7::bigint * interval '1 second') RETURNING id",
        )
        .bind(tenant.organization)
        .bind(tenant.project)
        .bind(creator)
        .bind(state)
        .bind(request)
        .bind(key)
        .bind(expires_in)
        .fetch_one(self.db)
        .await
        .expect("export")
    }

    async fn ready(&self, tenant: &Tenant, creator: Uuid, request: Value, key: &[u8]) -> Uuid {
        self.export(tenant, creator, "ready", request, Some(key), Some(86_400))
            .await
    }

    /// A pending `property_key` hold (`registry reconcile`, ADR-0008 p. 14).
    async fn hold(&mut self, tenant: &Tenant, key_name: &str, voided: bool) {
        sqlx::query(
            "INSERT INTO public.registry_hold (registry_seq,kind,organization_id,project_id,key_name,voided_at) \
             VALUES ($1,'property_key',$2,$3,$4,CASE WHEN $5 THEN now() END)",
        )
        .bind(self.next_hold)
        .bind(tenant.organization)
        .bind(tenant.project)
        .bind(key_name)
        .bind(voided)
        .execute(self.db)
        .await
        .expect("hold");
        self.next_hold += 1;
    }
}

fn overview(filters: &[&str]) -> Value {
    json!({"datasets": ["overview"], "filters": filters})
}

/// `export_open` as the API process would call it, in a rolled-back session.
async fn open(db: &PgPool, export: Uuid, user: Uuid) -> Result<Vec<u8>, (String, String)> {
    let mut tx = session_as(db, "cp_api").await;
    let opened = sqlx::query_scalar::<_, Option<Vec<u8>>>(OPEN)
        .bind(export)
        .bind(user)
        .fetch_one(&mut *tx)
        .await;
    tx.rollback().await.expect("rollback");
    opened
        .map(|key| key.expect("a ready export has a key"))
        .map_err(|error| failure(&error))
}

fn refused(expected: (&str, &str)) -> Result<Vec<u8>, (String, String)> {
    Err((expected.0.to_owned(), expected.1.to_owned()))
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn export_open_returns_key_only_to_creator_member() {
    let database = Database::new().await;
    let db = &database.admin;
    let seed = Seed::new(db);
    let tenant = seed.tenant().await;
    let viewer = seed.member(&tenant, "viewer").await;
    let admin = seed.member(&tenant, "admin").await;
    let outsider = seed.user("outsider").await;

    let owners = seed
        .ready(&tenant, tenant.owner, overview(&[]), b"owner-key")
        .await;
    let viewers = seed
        .ready(&tenant, viewer, overview(&[]), b"viewer-key")
        .await;
    assert_eq!(
        open(db, owners, tenant.owner).await,
        Ok(b"owner-key".to_vec())
    );
    assert_eq!(open(db, viewers, viewer).await, Ok(b"viewer-key".to_vec()));

    // A foreign export looks absent: another creator, an outsider, an unknown id.
    assert_eq!(open(db, owners, admin).await, refused(NOT_FOUND));
    assert_eq!(open(db, viewers, tenant.owner).await, refused(NOT_FOUND));
    assert_eq!(open(db, owners, outsider).await, refused(NOT_FOUND));
    assert_eq!(
        open(db, Uuid::new_v4(), tenant.owner).await,
        refused(NOT_FOUND)
    );

    for state in ["queued", "running", "failed"] {
        let unfinished = seed
            .export(&tenant, tenant.owner, state, overview(&[]), None, None)
            .await;
        assert_eq!(
            open(db, unfinished, tenant.owner).await,
            refused(NOT_READY),
            "{state}"
        );
    }
    let expired = seed
        .export(
            &tenant,
            tenant.owner,
            "expired",
            overview(&[]),
            None,
            Some(-60),
        )
        .await;
    assert_eq!(open(db, expired, tenant.owner).await, refused(EXPIRED));
    let past = seed
        .export(
            &tenant,
            tenant.owner,
            "ready",
            overview(&[]),
            Some(b"late"),
            Some(-1),
        )
        .await;
    assert_eq!(open(db, past, tenant.owner).await, refused(EXPIRED));

    // An excluded member loses the export they created.
    sqlx::query("DELETE FROM public.membership WHERE organization_id=$1 AND user_id=$2")
        .bind(tenant.organization)
        .bind(viewer)
        .execute(db)
        .await
        .expect("exclude the viewer");
    assert_eq!(open(db, viewers, viewer).await, refused(NOT_FOUND));
    assert_keys_untouched(db, &tenant).await;
}

/// The checks only read: no refusal or success changes a row.
async fn assert_keys_untouched(db: &PgPool, tenant: &Tenant) {
    let ready: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.export WHERE organization_id=$1 AND state='ready' AND enc_identity IS NOT NULL",
    )
    .bind(tenant.organization)
    .fetch_one(db)
    .await
    .expect("ready exports");
    assert_eq!(
        ready, 3,
        "owner, viewer and the past-due ready row keep their keys"
    );
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn export_open_refuses_exports_touched_by_a_held_key() {
    let database = Database::new().await;
    let db = &database.admin;
    let mut seed = Seed::new(db);
    let tenant = seed.tenant().await;
    let other = seed.tenant().await;
    let owner = tenant.owner;
    seed.hold(&tenant, "plan", false).await;
    seed.hold(&tenant, "tier", true).await;
    seed.hold(&other, "path_hint", false).await;

    let filtered = seed
        .ready(
            &tenant,
            owner,
            overview(&["path:is:/a", "prop:plan:is:pro"]),
            b"k1",
        )
        .await;
    let breakdowns = json!({"datasets": ["overview", "breakdowns"], "filters": []});
    let broken_down = seed.ready(&tenant, owner, breakdowns, b"k2").await;
    assert_eq!(open(db, filtered, owner).await, refused(EXPIRED));
    assert_eq!(open(db, broken_down, owner).await, refused(EXPIRED));

    // Unrelated filters, a voided hold and another project's hold do not apply.
    let unrelated = seed
        .ready(
            &tenant,
            owner,
            overview(&["path:is:/plan", "prop:planet:is:x"]),
            b"k3",
        )
        .await;
    let voided = seed
        .ready(&tenant, owner, overview(&["prop:tier:is:gold"]), b"k4")
        .await;
    let elsewhere = seed
        .ready(&tenant, owner, overview(&["prop:path_hint:is:x"]), b"k5")
        .await;
    assert_eq!(open(db, unrelated, owner).await, Ok(b"k3".to_vec()));
    assert_eq!(open(db, voided, owner).await, Ok(b"k4".to_vec()));
    assert_eq!(open(db, elsewhere, owner).await, Ok(b"k5".to_vec()));
    let other_broken_down = json!({"datasets": ["breakdowns"], "filters": []});
    let other_export = seed
        .ready(&other, other.owner, other_broken_down, b"k6")
        .await;
    assert_eq!(open(db, other_export, other.owner).await, refused(EXPIRED));
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn export_open_execute_only_cp_api() {
    let database = Database::new().await;
    let db = &database.admin;
    let seed = Seed::new(db);
    let tenant = seed.tenant().await;
    let export = seed
        .ready(&tenant, tenant.owner, overview(&[]), b"key")
        .await;
    for role in FOREIGN_ROLES {
        let mut tx = session_as(db, role).await;
        let denied = sqlx::query(OPEN)
            .bind(export)
            .bind(tenant.owner)
            .fetch_one(&mut *tx)
            .await
            .expect_err(role);
        let (code, message) = failure(&denied);
        assert_eq!(code, INSUFFICIENT_PRIVILEGE, "{role}");
        assert!(message.contains("permission denied"), "{role}: {message}");
        tx.rollback().await.expect("rollback");
    }
    let superuser = sqlx::query(OPEN)
        .bind(export)
        .bind(tenant.owner)
        .fetch_one(db)
        .await
        .expect_err("the fixture superuser is not cp_api");
    assert_eq!(
        failure(&superuser),
        (
            INSUFFICIENT_PRIVILEGE.to_owned(),
            "unauthorized function caller".to_owned()
        )
    );
}

/// A-1 and D-6: the export job sets `expires_at`; the janitor stamps
/// `finished_at`, sums `size_bytes` and clears `object_key`. Neither reads the key.
#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn export_grants_match_model() {
    let database = Database::new().await;
    let db = &database.admin;
    let seed = Seed::new(db);
    let tenant = seed.tenant().await;
    let running = seed
        .export(&tenant, tenant.owner, "running", overview(&[]), None, None)
        .await;

    let mut api = session_as(db, "cp_api").await;
    let ready = sqlx::query(
        "UPDATE public.export SET state='ready',enc_identity=$2,object_key=$3,size_bytes=10,finished_at=now(),expires_at=now()+interval '7 days' WHERE id=$1",
    )
    .bind(running)
    .bind(b"fresh".as_slice())
    .bind(format!("exports/{running}.zip.age"))
    .execute(&mut *api)
    .await
    .expect("cp_api sets expires_at with ready");
    assert_eq!(ready.rows_affected(), 1);
    api.commit().await.expect("commit ready");

    let mut janitor = session_as(db, "cp_janitor").await;
    let expired = sqlx::query(
        "UPDATE public.export SET enc_identity=NULL,state='expired',finished_at=now() WHERE id=$1 AND state='ready'",
    )
    .bind(running)
    .execute(&mut *janitor)
    .await
    .expect("janitor expires and stamps finished_at");
    assert_eq!(expired.rows_affected(), 1);
    let stored: Option<i64> = sqlx::query_scalar(
        "SELECT sum(size_bytes)::bigint FROM public.export WHERE state IN ('expired','failed') AND object_key IS NOT NULL",
    )
    .fetch_one(&mut *janitor)
    .await
    .expect("janitor reads size_bytes");
    assert_eq!(stored, Some(10));
    let cleared =
        sqlx::query("UPDATE public.export SET object_key=NULL WHERE id=$1 AND state='expired'")
            .bind(running)
            .execute(&mut *janitor)
            .await
            .expect("janitor clears object_key");
    assert_eq!(cleared.rows_affected(), 1);
    janitor.commit().await.expect("commit janitor");

    for role in ["cp_api", "cp_janitor"] {
        let mut tx = session_as(db, role).await;
        let denied = sqlx::query("SELECT enc_identity FROM public.export LIMIT 1")
            .fetch_optional(&mut *tx)
            .await
            .expect_err(role);
        assert_eq!(
            failure(&denied).0,
            INSUFFICIENT_PRIVILEGE,
            "{role} reads no key"
        );
        tx.rollback().await.expect("rollback");
    }
    let mut janitor = session_as(db, "cp_janitor").await;
    let denied = sqlx::query("UPDATE public.export SET expires_at=now() WHERE id=$1")
        .bind(running)
        .execute(&mut *janitor)
        .await
        .expect_err("expires_at stays the export job's");
    assert_eq!(failure(&denied).0, INSUFFICIENT_PRIVILEGE);
}

//! The Garage store with a PUT counter, the runner's pool and the outbox rows
//! of every origin: a key deletion and a project fence through the ready
//! functions, and an account deletion as stage 1 left it (no job).

use crate::lifecycle::{organization, schedule};
use crate::seed::{due_now, fence, member, project, property_keys};
use metrilark_storage::lifecycle_copy::{
    CopyPrefix, CopyStore, GetFuture, LifecycleCopy, ListFuture, PutFuture, S3Copy, S3CopySettings,
};
use sqlx::{Executor, PgPool};
use std::sync::atomic::{AtomicUsize, Ordering};
use uuid::Uuid;

pub const PROJECT_NAME: &str = "Ivan Petrov Consulting";

/// Counts PUTs so a repeat is seen to write nothing.
#[derive(Debug)]
pub struct Counting {
    inner: S3Copy,
    puts: AtomicUsize,
}

impl Counting {
    pub fn puts(&self) -> usize {
        self.puts.load(Ordering::SeqCst)
    }
}

impl LifecycleCopy for Counting {
    fn put<'a>(&'a self, key: &'a str, body: Vec<u8>) -> PutFuture<'a> {
        self.puts.fetch_add(1, Ordering::SeqCst);
        self.inner.put(key, body)
    }
}

impl CopyStore for Counting {
    fn put_new<'a>(&'a self, key: &'a str, body: Vec<u8>) -> PutFuture<'a> {
        self.puts.fetch_add(1, Ordering::SeqCst);
        self.inner.put_new(key, body)
    }
    fn get<'a>(&'a self, key: &'a str) -> GetFuture<'a> {
        self.inner.get(key)
    }
    fn list(&self, prefix: CopyPrefix) -> ListFuture<'_> {
        self.inner.list(prefix)
    }
}

/// The `evidence` bucket of the CI Garage (scripts/dev/garage-init.sh).
pub fn garage() -> Counting {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let inner = S3Copy::new(S3CopySettings {
        endpoint: format!("http://127.0.0.1:{}", var("METRILARK_DEV_S3_PORT")),
        bucket: "evidence".into(),
        region: "garage".into(),
        path_style: true,
        access_key_id: var("METRILARK_DEV_S3_ACCESS_KEY_ID").into(),
        secret_access_key: var("METRILARK_DEV_S3_SECRET_KEY").into(),
    })
    .expect("client");
    Counting {
        inner,
        puts: AtomicUsize::new(0),
    }
}

/// A pool whose `session_user` is the runner, as in production.
pub async fn runner_pool(admin: &PgPool) -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .after_connect(|connection, _| {
            Box::pin(async move {
                connection
                    .execute("SET SESSION AUTHORIZATION cp_deletion_runner")
                    .await
                    .map(|_| ())
            })
        })
        .connect_with((*admin.connect_options()).clone())
        .await
        .expect("runner pool")
}

/// Every copy test database starts its sequences at 1, but the bucket is
/// shared: a random start keeps one run's keys apart from another's.
pub async fn fresh_sequences(db: &PgPool) {
    let start = i64::try_from(Uuid::new_v4().as_u128() % 1_000_000_000_000).expect("start") + 1;
    sqlx::query(
        "SELECT setval('public.deletion_registry_seq',$1),setval('public.lifecycle_seq',$1)",
    )
    .bind(start)
    .execute(db)
    .await
    .expect("sequences");
}

pub struct Seeded {
    pub emails: Vec<String>,
}

pub async fn seed(db: &PgPool) -> Seeded {
    fresh_sequences(db).await;
    let org = organization(db).await;
    let admin = member(db, org, "admin").await;
    let site = project(db, org, PROJECT_NAME).await;
    property_keys(db, site, org.owner).await;
    let job = schedule(db, ("project", site), Some(admin))
        .await
        .expect("schedule");
    due_now(db, job).await;
    fence(db, job).await.expect("fence");
    account_deleted_in_stage_one(db).await;
    let emails = sqlx::query_scalar("SELECT email FROM public.user WHERE email IS NOT NULL")
        .fetch_all(db)
        .await
        .expect("emails");
    Seeded { emails }
}

/// The rows `account_delete_request` leaves: a `user` entry and a `deleted`
/// event without a job, both queued for the copy.
pub async fn account_deleted_in_stage_one(db: &PgPool) -> Uuid {
    let user = Uuid::new_v4();
    let mut tx = db.begin().await.expect("tx");
    sqlx::query(
        "WITH entry AS (INSERT INTO public.deletion_registry (registry_seq,id,kind,user_id) \
         VALUES (nextval('public.deletion_registry_seq'),uuidv7(),'user',$1) RETURNING registry_seq) \
         INSERT INTO public.registry_copy_outbox (registry_seq) SELECT registry_seq FROM entry",
    )
    .bind(user)
    .execute(&mut *tx)
    .await
    .expect("user entry");
    sqlx::query(
        "WITH event AS (INSERT INTO public.lifecycle_event (lifecycle_seq,target_kind,target_id,event) \
         VALUES (nextval('public.lifecycle_seq'),'user',$1,'deleted') RETURNING lifecycle_seq) \
         INSERT INTO public.registry_copy_outbox (lifecycle_seq) SELECT lifecycle_seq FROM event",
    )
    .bind(user)
    .execute(&mut *tx)
    .await
    .expect("user event");
    tx.commit().await.expect("commit");
    user
}

pub async fn outbox(db: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM public.registry_copy_outbox")
        .fetch_one(db)
        .await
        .expect("outbox")
}

/// The keys the copy must hold for this database, from its own rows.
pub async fn expected_keys(db: &PgPool) -> Vec<String> {
    let mut keys: Vec<String> = sqlx::query_scalar(
        "SELECT format('registry/%s-%s-%s.json',registry_seq,kind,id) FROM public.deletion_registry \
         UNION ALL SELECT format('lifecycle/%s-%s-%s.json',lifecycle_seq, \
         coalesce(deletion_job_id,'00000000-0000-0000-0000-000000000000'::uuid),event) \
         FROM public.lifecycle_event WHERE event<>'cancelled'",
    )
    .fetch_all(db)
    .await
    .expect("keys");
    keys.sort();
    keys
}

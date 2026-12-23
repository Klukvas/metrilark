//! Rows of every table `control_plane_purge` clears (ADR-0007 п. 12), written
//! by the fixture superuser, and an in-memory export bucket.
use metrilark_storage::export_store::{
    ExportBody, ExportObjectKey, ExportObjects, ExportPrefix, ExportStoreError, StoreFuture,
    StoredObject,
};
use sqlx::PgPool;
use std::ops::Range;
use std::sync::Mutex;
use uuid::Uuid;

const HOUR: &str = "(date_trunc('hour',now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')";

/// `$1` project, `$2` environment, `$3` organization, `$4` user.
const PROJECT_ROWS: &[&str] = &[
    "INSERT INTO public.project_settings (project_id) VALUES ($1) ON CONFLICT DO NOTHING",
    "INSERT INTO public.project_domain (project_id,hostname) VALUES ($1,'purge.example')",
    "WITH g AS (INSERT INTO public.goal (project_id,definition) VALUES ($1,'{\"name\":\"Signup\",\"match\":{\"type\":\"path\"}}') RETURNING id) \
     UPDATE public.project SET primary_goal_id=(SELECT id FROM g) WHERE id=$1",
    "INSERT INTO public.funnel (project_id,definition) VALUES ($1,'{\"name\":\"Funnel\",\"steps\":[{},{}],\"window\":\"visit\"}')",
    "INSERT INTO public.property_key_registry (project_id,key,status,first_seen_on,last_seen_on) VALUES ($1,'plan','allowed',current_date,current_date)",
    "INSERT INTO public.frozen_day_digest (project_id,environment_id,analytic_date,metrics_v,visitors,visits,pageviews,events,dim_hash) \
     VALUES ($1,$2,current_date,1,0,0,0,0,decode(repeat('ab',32),'hex'))",
    "INSERT INTO public.data_gaps (project_id,environment_id,from_ts,to_ts,reason) VALUES ($1,$2,now()-interval '1 hour',now(),'journal_new_epoch')",
    "INSERT INTO public.diagnostic_token (project_id,environment_id,source_class,token_hash,expires_at,created_by) \
     VALUES ($1,$2,'trusted_server',public.gen_random_bytes(32),now()+interval '1 hour',$4)",
    "INSERT INTO public.export (organization_id,project_id,generation,requested_by,request) VALUES ($3,$1,1,$4,'{}')",
    "INSERT INTO public.sdk_release (sdk_name,major,minor,patch,released_at) VALUES ('node',9,0,0,now()) ON CONFLICT DO NOTHING",
    "INSERT INTO public.sdk_version_seen (project_id,environment_id,source_class,sdk_name,major,minor,patch,first_seen_at,last_seen_at,hours_seen) \
     VALUES ($1,$2,'trusted_server','node',9,0,0,HOUR,HOUR,1)",
    "INSERT INTO public.ingest_outcome_hourly (project_id,environment_id,source_class,hour_utc,outcome,events) VALUES ($1,$2,'trusted_server',HOUR,'accepted',1)",
    "INSERT INTO public.ingest_last (project_id,environment_id,source_class) VALUES ($1,$2,'trusted_server')",
    "INSERT INTO public.event_name_registry (project_id,name,source_class,first_seen_on,last_seen_on) VALUES ($1,'signup','trusted_server',current_date,current_date)",
    "UPDATE public.environment SET ingest_paused_at=now(),ingest_pause_reason='maintenance',paused_by=$4 WHERE id=$2",
    "UPDATE public.backend_key SET name='Production key',created_by=$4 WHERE environment_id=$2",
];

/// `$1` organization, `$2` project, `$3` user.
const ORGANIZATION_ROWS: &[&str] = &[
    "INSERT INTO public.invitation (organization_id,role,invited_by) VALUES ($1,'viewer',$3)",
    "INSERT INTO public.quota_state (organization_id,window_start,stop_state,seeded_epoch) VALUES ($1,HOUR,'{}',1)",
    "INSERT INTO public.quota_state_project (organization_id,window_start,project_id,prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic) \
     VALUES ($1,HOUR,$2,0,0,0,0,0,0)",
    "INSERT INTO public.quota_notice (organization_id,window_start,threshold) VALUES ($1,HOUR,'80')",
    "INSERT INTO public.quota_window_close (organization_id,window_start,window_end,plan_id,included_events,billable_units,over_100) \
     VALUES ($1,HOUR - interval '30 days',HOUR,'paid_100k',100,1,false)",
];

/// Tables keyed by project that the purge empties.
pub const PROJECT_TABLES: &[&str] = &[
    "project_settings",
    "project_domain",
    "goal",
    "funnel",
    "property_key_registry",
    "frozen_day_digest",
    "data_gaps",
    "diagnostic_token",
    "export",
    "sdk_version_seen",
    "ingest_outcome_hourly",
    "ingest_last",
    "event_name_registry",
];

/// Tables keyed by organization that an organization's purge empties.
pub const ORGANIZATION_TABLES: &[&str] = &[
    "membership",
    "invitation",
    "export",
    "quota_state",
    "quota_state_project",
    "quota_notice",
    "quota_window_close",
];

pub async fn environment(db: &PgPool, project: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT id FROM public.environment WHERE project_id=$1")
        .bind(project)
        .fetch_one(db)
        .await
        .expect("environment")
}

pub async fn project_rows(db: &PgPool, organization: Uuid, project: Uuid, user: Uuid) {
    let environment = environment(db, project).await;
    for sql in PROJECT_ROWS {
        sqlx::query(sqlx::AssertSqlSafe(sql.replace("HOUR", HOUR)))
            .bind(project)
            .bind(environment)
            .bind(organization)
            .bind(user)
            .execute(db)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
}

pub async fn organization_rows(db: &PgPool, organization: Uuid, project: Uuid, user: Uuid) {
    for sql in ORGANIZATION_ROWS {
        sqlx::query(sqlx::AssertSqlSafe(sql.replace("HOUR", HOUR)))
            .bind(organization)
            .bind(project)
            .bind(user)
            .execute(db)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
}

/// Rows of `table` whose `column` is `id`.
pub async fn count(db: &PgPool, table: &str, column: &str, id: Uuid) -> i64 {
    let sql = format!("SELECT count(*) FROM public.{table} WHERE {column}=$1");
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_one(db)
        .await
        .expect("count")
}

/// An export of each live state, with its key; returns their ids.
pub async fn exports(db: &PgPool, organization: Uuid, project: Uuid, user: Uuid) -> [Uuid; 3] {
    let mut ids = [Uuid::nil(); 3];
    for (slot, state) in ids.iter_mut().zip(["ready", "queued", "running"]) {
        *slot = sqlx::query_scalar(
            "INSERT INTO public.export (organization_id,project_id,generation,requested_by,state,request,enc_identity,expires_at) \
             VALUES ($1,$2,1,$3,$4,'{}',decode('abab','hex'),CASE WHEN $4='ready' THEN now()+interval '1 day' END) RETURNING id",
        )
        .bind(organization)
        .bind(project)
        .bind(user)
        .bind(state)
        .fetch_one(db)
        .await
        .expect("export");
    }
    ids
}

/// The bucket in memory. `late` lands under its prefix on the first listing:
/// an upload that raced the step's delete.
#[derive(Debug, Default)]
pub struct Bucket {
    keys: Mutex<Vec<String>>,
    late: Mutex<Option<String>>,
}

impl Bucket {
    pub fn insert(&self, key: String) {
        self.keys.lock().expect("keys").push(key);
    }

    pub fn upload_late(&self, key: String) {
        *self.late.lock().expect("late") = Some(key);
    }

    pub fn under(&self, prefix: &ExportPrefix) -> Vec<String> {
        let keys = self.keys.lock().expect("keys");
        keys.iter()
            .filter(|key| prefix.contains(key))
            .cloned()
            .collect()
    }
}

impl ExportObjects for Bucket {
    fn put<'a>(&'a self, key: &'a ExportObjectKey, _body: ExportBody) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            self.insert(key.as_str().to_owned());
            Ok(())
        })
    }
    fn get_range<'a>(
        &'a self,
        _key: &'a ExportObjectKey,
        _range: Range<u64>,
    ) -> StoreFuture<'a, Vec<u8>> {
        Box::pin(async { Err(ExportStoreError::NotFound) })
    }
    fn list<'a>(&'a self, prefix: &'a ExportPrefix) -> StoreFuture<'a, Vec<StoredObject>> {
        Box::pin(async move {
            if let Some(key) = self.late.lock().expect("late").take() {
                self.insert(key);
            }
            Ok(self
                .under(prefix)
                .into_iter()
                .map(|key| StoredObject { key, size: 1 })
                .collect())
        })
    }
    fn delete<'a>(&'a self, key: &'a ExportObjectKey) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            self.keys
                .lock()
                .expect("keys")
                .retain(|kept| kept != key.as_str());
            Ok(())
        })
    }
    fn delete_prefix<'a>(&'a self, prefix: &'a ExportPrefix) -> StoreFuture<'a, usize> {
        Box::pin(async move {
            let mut keys = self.keys.lock().expect("keys");
            let before = keys.len();
            keys.retain(|key| !prefix.contains(key));
            Ok(before - keys.len())
        })
    }
}

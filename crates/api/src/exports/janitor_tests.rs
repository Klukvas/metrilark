//! The nightly export janitor of 4-06 S20 against the dedicated task
//! PostgreSQL of auth_ci.py, under the real `cp_janitor` grants, and the
//! deletion runner of S14 under `cp_deletion_runner` for the pause. The
//! janitor sees the whole shared database: every assertion is on the test's
//! own rows, and the bucket is the in-memory one of the job tests.
use super::job_tests::Bucket;
use crate::tenancy::usage_fixture::{psql, settings, uuid};
use chrono::{DateTime, Utc};
use metrilark_processing::deletion::ack::{AckClock, JournalSide};
use metrilark_processing::deletion::ch::MaintError;
use metrilark_processing::deletion::runner::{Runner, TickReport};
use metrilark_processing::deletion::steps::{StepFuture, Verdict, Verifier};
use metrilark_processing::journal::LeaderError;
use metrilark_storage::deletion_runner::jobs::OpenJob;
use metrilark_storage::export_store::{ExportBody, ExportObjectKey, ExportObjects};
use metrilark_storage::janitor::{JanitorCounts, PgJanitor};
use metrilark_storage::lifecycle_copy::{
    CopyPrefix, CopyStore, GetFuture, LifecycleCopy, ListFuture, PutFuture,
};
use std::sync::Arc;
use uuid::Uuid;

const HOUR: i64 = 60 * 60;
const DAY: i64 = 24 * HOUR;

/// One organization with one project and its owner, made by the superuser.
struct Site {
    organization: Uuid,
    project: Uuid,
    owner: Uuid,
}

fn site(label: &str) -> Site {
    let email = format!("janitor-{label}-{}@example.test", Uuid::new_v4().simple());
    let rows = psql(
        "postgres",
        &[("email", email)],
        r#"
BEGIN;
INSERT INTO public."user" (email,email_canonical) VALUES (:'email',:'email') RETURNING id AS owner \gset
INSERT INTO public.organization (name,created_by) VALUES ('Janitor org',:'owner') RETURNING id AS org \gset
INSERT INTO public.membership (organization_id,user_id,role) VALUES (:'org',:'owner','owner');
INSERT INTO public.project (organization_id,name,timezone) VALUES (:'org','Janitor site','UTC') RETURNING id AS project \gset
COMMIT;
SELECT 'owner|' || :'owner';
SELECT 'org|' || :'org';
SELECT 'project|' || :'project';
"#,
    );
    Site {
        organization: uuid(&rows, "org"),
        project: uuid(&rows, "project"),
        owner: uuid(&rows, "owner"),
    }
}

/// The server clock, whole seconds: the janitor's `now` in production.
fn server_now() -> DateTime<Utc> {
    let rows = psql(
        "postgres",
        &[],
        "SELECT 'now|' || floor(extract(epoch FROM now()))::bigint;",
    );
    DateTime::from_timestamp(rows["now"].parse().expect("epoch"), 0).expect("now")
}

/// An export row as a job leaves it; times are seconds from `now`.
struct Row {
    state: &'static str,
    created: i64,
    finished: Option<i64>,
    expires: Option<i64>,
    object: bool,
    size: Option<i64>,
}

impl Row {
    /// Downloadable until `expires`; built a week ago.
    fn ready(expires: i64, size: i64) -> Self {
        Self {
            state: "ready",
            created: -8 * DAY,
            finished: Some(-7 * DAY),
            expires: Some(expires),
            object: true,
            size: Some(size),
        }
    }

    /// Expired at `expires`; `object` while the file is still stored.
    fn expired(expires: i64, object: bool, size: i64) -> Self {
        Self {
            state: "expired",
            created: expires - 8 * DAY,
            finished: Some(expires - 7 * DAY),
            expires: Some(expires),
            object,
            size: Some(size),
        }
    }

    fn failed(finished: i64, object: bool, size: Option<i64>) -> Self {
        Self {
            state: "failed",
            created: finished - HOUR,
            finished: Some(finished),
            expires: None,
            object,
            size,
        }
    }

    /// `queued` or `running` (a claimed job already holds its key).
    fn unfinished(state: &'static str, created: i64) -> Self {
        Self {
            state,
            created,
            finished: None,
            expires: None,
            object: state == "running",
            size: None,
        }
    }

    fn insert(&self, site: &Site, now: DateTime<Utc>) -> (Uuid, ExportObjectKey) {
        let id = Uuid::new_v4();
        let key = ExportObjectKey::new(site.organization, site.project, id);
        let at = |offset: Option<i64>| {
            offset.map_or_else(String::new, |s| (now.timestamp() + s).to_string())
        };
        let vars = [
            ("id", id.to_string()),
            ("org", site.organization.to_string()),
            ("project", site.project.to_string()),
            ("owner", site.owner.to_string()),
            ("state", self.state.to_owned()),
            (
                "key",
                if self.object {
                    key.as_str().to_owned()
                } else {
                    String::new()
                },
            ),
            (
                "size",
                self.size.map_or_else(String::new, |s| s.to_string()),
            ),
            ("created", at(Some(self.created))),
            ("finished", at(self.finished)),
            ("expires", at(self.expires)),
        ];
        psql(
            "postgres",
            &vars,
            r#"
INSERT INTO public.export (id,organization_id,project_id,generation,requested_by,state,request,object_key,enc_identity,size_bytes,error_code,created_at,finished_at,expires_at)
VALUES (:'id',:'org',:'project',1,:'owner',:'state','{}',NULLIF(:'key',''),
  CASE WHEN :'state' IN ('ready') THEN decode('00','hex') END,NULLIF(:'size','')::bigint,
  CASE WHEN :'state'='failed' THEN 'internal_error' END,to_timestamp(:'created'::bigint),
  to_timestamp(NULLIF(:'finished','')::bigint),to_timestamp(NULLIF(:'expires','')::bigint));
"#,
        );
        (id, key)
    }
}

/// `state,error_code,key nulled,object_key,finished_at epoch`; `gone` once deleted.
fn export_row(id: Uuid) -> String {
    let rows = psql(
        "postgres",
        &[("id", id.to_string())],
        r#"
SELECT 'row|' || coalesce((SELECT state||','||coalesce(error_code,'')||','||(enc_identity IS NULL)||','||coalesce(object_key,'')||','||coalesce(floor(extract(epoch FROM finished_at))::bigint::text,'')
  FROM public.export WHERE id=:'id'),'gone');
"#,
    );
    rows["row"].clone()
}

fn janitor(bucket: Option<&Arc<Bucket>>) -> PgJanitor {
    let janitor = PgJanitor::new(&settings("cp_janitor")).expect("janitor");
    match bucket {
        Some(bucket) => janitor.with_exports(bucket.clone()),
        None => janitor,
    }
}

async fn night(janitor: &PgJanitor, now: DateTime<Utc>) -> JanitorCounts {
    let run = janitor.run_at_for_test(now).await.expect("janitor run");
    assert!(run.ran && !run.paused, "{run:?}");
    run
}

async fn stored(bucket: &Bucket, key: &ExportObjectKey) {
    bucket
        .put(key, ExportBody::Bytes(vec![7; 16]))
        .await
        .expect("object");
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles (scripts/ci/auth_ci.py)"]
async fn janitor_expires_ready_and_times_out_stuck_exports() {
    let site = site("expiry");
    let now = server_now();
    let (due, due_key) = Row::ready(-60, 100).insert(&site, now);
    let (live, live_key) = Row::ready(HOUR, 100).insert(&site, now);
    let (stuck, stuck_key) = Row::unfinished("running", -DAY).insert(&site, now);
    let (young, _) = Row::unfinished("queued", -DAY + 60).insert(&site, now);
    let (month, _) = Row::failed(-30 * DAY, false, None).insert(&site, now);
    let (inside, _) = Row::failed(-30 * DAY + HOUR, false, None).insert(&site, now);

    let run = night(&janitor(None), now).await;
    assert!(
        run.exports_expired >= 1 && run.exports_timed_out >= 1,
        "{run:?}"
    );
    assert!(run.exports_deleted >= 1, "{run:?}");
    assert_eq!(
        export_row(due),
        format!(
            "expired,,true,{},{}",
            due_key.as_str(),
            now.timestamp() - 7 * DAY
        )
    );
    assert_eq!(
        export_row(live),
        format!(
            "ready,,false,{},{}",
            live_key.as_str(),
            now.timestamp() - 7 * DAY
        )
    );
    let timed_out = export_row(stuck);
    let (head, finished) = timed_out.rsplit_once(',').expect("finished_at");
    assert_eq!(head, format!("failed,timeout,true,{}", stuck_key.as_str()));
    let finished: i64 = finished.parse().expect("finished_at is set");
    assert!(
        (now.timestamp()..now.timestamp() + 300).contains(&finished),
        "{finished} vs {now}"
    );
    assert_eq!(export_row(young), "queued,,true,,");
    assert_eq!(export_row(month), "gone", "30 days past finished_at");
    assert!(export_row(inside).starts_with("failed,internal_error"));
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles (scripts/ci/auth_ci.py)"]
async fn export_objects_without_key_deleted_within_48h() {
    let site = site("objects");
    let now = server_now();
    let bucket = Arc::new(Bucket::default());
    let mut rows = Vec::new();
    for row in [
        Row::expired(-47 * HOUR, true, 10),
        Row::failed(0, true, Some(20)),
        Row::ready(DAY, 30),
    ] {
        let (id, key) = row.insert(&site, now);
        stored(&bucket, &key).await;
        rows.push((id, key));
    }
    let before = janitor(None).export_gauges().await.expect("gauges");
    assert!(before.oldest_keyless_seconds >= 47 * HOUR, "{before:?}");

    let run = night(&janitor(Some(&bucket)), now).await;
    assert!(run.export_objects >= 2, "{run:?}");
    let [
        (expired, expired_key),
        (failed, failed_key),
        (ready, ready_key),
    ] = &rows[..]
    else {
        panic!("three rows");
    };
    assert_eq!(bucket.object(expired_key), None);
    assert_eq!(
        bucket.object(failed_key),
        None,
        "a fresh keyless object goes the same night"
    );
    assert!(bucket.object(ready_key).is_some());
    assert!(export_row(*expired).starts_with("expired,,true,,"));
    assert!(export_row(*failed).starts_with("failed,internal_error,true,,"));
    assert_eq!(
        export_row(*ready).split(',').nth(3),
        Some(ready_key.as_str())
    );
    let again = night(&janitor(Some(&bucket)), now).await;
    assert!(bucket.object(ready_key).is_some(), "{again:?}");
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles (scripts/ci/auth_ci.py)"]
async fn exports_stored_bytes_counts_rows_with_objects() {
    let site = site("bytes");
    let now = server_now();
    let gauges = || async { janitor(None).export_gauges().await.expect("gauges") };
    let before = gauges().await;
    let rows = [
        Row::ready(DAY, 1_000),
        Row::failed(-HOUR, true, Some(200)),
        Row::expired(-DAY, false, 50),
        Row::unfinished("running", -60),
    ];
    let ids = rows.map(|row| row.insert(&site, now).0);
    let after = gauges().await;
    assert_eq!(
        after.stored_bytes - before.stored_bytes,
        1_200,
        "only rows that hold an object"
    );
    assert!(after.oldest_keyless_seconds >= HOUR, "{after:?}");
    // The keyless object of this test leaves with its row.
    let ids = format!("{{{}}}", ids.map(|id| id.to_string()).join(","));
    psql(
        "postgres",
        &[("ids", ids)],
        "DELETE FROM public.export WHERE id=ANY(:'ids'::uuid[]);",
    );
    assert_eq!(gauges().await.stored_bytes, before.stored_bytes);
}

/// A deletion job of `site`'s project; `completed` in seconds from now.
fn deletion_job(site: &Site, state: &str, completed: Option<i64>) -> Uuid {
    let completed = completed.map_or_else(String::new, |s| s.to_string());
    let vars = [
        ("org", site.organization.to_string()),
        ("project", site.project.to_string()),
        ("state", state.to_owned()),
        ("completed", completed),
    ];
    let rows = psql(
        "postgres",
        &vars,
        r#"
INSERT INTO public.deletion_job (kind,organization_id,project_id,state,lifecycle_seq,purge_after,completed_at,target_name)
VALUES ('project',:'org',:'project',:'state',1,now()-interval '3 days',now()+make_interval(secs => NULLIF(:'completed','')::bigint),'Janitor site')
RETURNING 'job|' || id;
"#,
    );
    uuid(&rows, "job")
}

/// One «deleted» letter of `job` to the owner; returns its id.
fn letter(site: &Site, job: Uuid) -> Uuid {
    let vars = [("owner", site.owner.to_string()), ("job", job.to_string())];
    let rows = psql(
        "postgres",
        &vars,
        "INSERT INTO public.notification_outbox (kind,user_id,deletion_job_id) VALUES ('project.deleted',:'owner',:'job') RETURNING 'letter|' || id;",
    );
    uuid(&rows, "letter")
}

fn settle(letter: Uuid, state: &str) {
    let vars = [("id", letter.to_string()), ("state", state.to_owned())];
    psql(
        "postgres",
        &vars,
        "UPDATE public.notification_outbox SET state=:'state' WHERE id=:'id';",
    );
}

fn target_name(job: Uuid) -> Option<String> {
    let rows = psql(
        "postgres",
        &[("id", job.to_string())],
        "SELECT 'name|' || coalesce(target_name,'<null>') FROM public.deletion_job WHERE id=:'id';",
    );
    Some(rows["name"].clone()).filter(|name| name != "<null>")
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles (scripts/ci/auth_ci.py)"]
async fn deletion_target_name_cleared_after_letters_terminal() {
    let (done_site, old_site, open_site) =
        (site("target-done"), site("target-old"), site("target-open"));
    let done = deletion_job(&done_site, "deleted", Some(-HOUR));
    let letters = [letter(&done_site, done), letter(&done_site, done)];
    let old = deletion_job(&old_site, "deleted", Some(-61 * DAY));
    let open = deletion_job(&open_site, "deleting.verifying", None);
    let now = server_now();

    night(&janitor(None), now).await;
    assert_eq!(
        target_name(done).as_deref(),
        Some("Janitor site"),
        "letters still open"
    );
    settle(letters[0], "sent");
    night(&janitor(None), now).await;
    assert!(target_name(done).is_some(), "one letter still open");
    settle(letters[1], "failed");
    let run = night(&janitor(None), now).await;
    assert!(run.deletion_targets >= 1, "{run:?}");
    assert_eq!(target_name(done), None, "every letter terminal");
    assert!(
        target_name(old).is_some(),
        "outside the 60-day retry window"
    );
    assert!(target_name(open).is_some(), "the job is not deleted yet");
    // No open job of this test stays behind in the shared database.
    psql(
        "postgres",
        &[("id", open.to_string())],
        "UPDATE public.deletion_job SET state='cancelled' WHERE id=:'id';",
    );
}

/// The copy, journal and clock of a runner that must stop at the pause.
#[derive(Debug)]
struct Untouched;

impl LifecycleCopy for Untouched {
    fn put<'a>(&'a self, _: &'a str, _: Vec<u8>) -> PutFuture<'a> {
        panic!("a paused runner writes no copy")
    }
}

impl CopyStore for Untouched {
    fn put_new<'a>(&'a self, _: &'a str, _: Vec<u8>) -> PutFuture<'a> {
        panic!("a paused runner writes no copy")
    }
    fn get<'a>(&'a self, _: &'a str) -> GetFuture<'a> {
        panic!("a paused runner reads no copy")
    }
    fn list(&self, _: CopyPrefix) -> ListFuture<'_> {
        panic!("a paused runner lists no copy")
    }
}

impl JournalSide for Untouched {
    async fn lead(&mut self) -> Result<bool, LeaderError> {
        panic!("a paused runner takes no leader lock")
    }
    async fn cursor_registry_seq(&mut self) -> Result<i64, LeaderError> {
        panic!("a paused runner reads no cursor")
    }
}

impl AckClock for Untouched {
    async fn now(&self) -> Result<DateTime<Utc>, MaintError> {
        panic!("a paused runner acknowledges nothing")
    }
}

impl Verifier for Untouched {
    fn verify<'a>(&'a self, _: &'a OpenJob) -> StepFuture<'a, Verdict> {
        panic!("a paused runner verifies nothing")
    }
}

/// A `maintenance_pause` row, removed again even when the test fails.
struct Pause(&'static str);

impl Pause {
    fn hold(job: &'static str) -> Self {
        psql(
            "postgres",
            &[("job", job.to_owned())],
            "INSERT INTO public.maintenance_pause (job,reason) VALUES (:'job','janitor test');",
        );
        Self(job)
    }
}

impl Drop for Pause {
    fn drop(&mut self) {
        psql(
            "postgres",
            &[("job", self.0.to_owned())],
            "DELETE FROM public.maintenance_pause WHERE job=:'job';",
        );
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles (scripts/ci/auth_ci.py)"]
async fn runner_and_janitor_idle_under_maintenance_pause() {
    let site = site("pause");
    let now = server_now();
    let bucket = Arc::new(Bucket::default());
    let (export, key) = Row::ready(-HOUR, 10).insert(&site, now);
    stored(&bucket, &key).await;
    let job = deletion_job(&site, "deleted", Some(-HOUR));
    let before = export_row(export);
    let pool = metrilark_storage::postgres::lazy_pool(&settings("cp_deletion_runner"), "runner_db")
        .expect("runner pool");
    let runner = Runner::new(
        pool,
        Arc::new(Untouched),
        Untouched,
        Vec::new(),
        Box::new(Untouched),
    );
    for job_name in ["retention", "all"] {
        let _pause = Pause::hold(job_name);
        let run = janitor(Some(&bucket))
            .run_at_for_test(now)
            .await
            .expect("paused run");
        assert!(run.paused && !run.ran, "{job_name}: {run:?}");
        assert_eq!(export_row(export), before, "{job_name}");
        assert!(bucket.object(&key).is_some(), "{job_name}");
        assert!(target_name(job).is_some(), "{job_name}");
    }
    for job_name in ["deletion_runner", "all"] {
        let _pause = Pause::hold(job_name);
        let report = runner
            .tick(&mut Untouched, Utc::now())
            .await
            .expect("paused tick");
        let idle = TickReport {
            paused: true,
            ..TickReport::default()
        };
        assert_eq!(report, idle, "{job_name}");
    }
    night(&janitor(Some(&bucket)), now).await;
    assert!(export_row(export).starts_with("expired,,true,,"));
    assert_eq!(bucket.object(&key), None);
    assert_eq!(target_name(job), None, "no letters: the name goes");
}

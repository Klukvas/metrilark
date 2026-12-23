//! The export job against the dedicated task PostgreSQL of auth_ci.py (4-06
//! S11), under real `cp_api` grants: the fair queue, `ready` with its key and
//! sizes, and every way a job ends without publishing. The bucket and the
//! report answers are fakes; their hooks change the database at the moment a
//! deletion, a hold or a removal would race the job. Every pass is scoped to
//! the test's own organizations: the database is shared with other suites.
use super::job::{
    EXPORT_SIZE_CAP_TOTAL, ExportRequest, FileWork, OPERATION, ReportSource, SourceError,
    SourceFuture, report,
};
use crate::tenancy::usage_fixture::{Member, app, get, member, organization, psql, settings, uuid};
use crate::{dto, http};
use metrilark_core::telemetry::{self, LogFormat};
use metrilark_query::export::{EXPORT_METRICS, ReportAnswers};
use metrilark_storage::export::{FailCode, PgExportJobs, RunningExport, SlotRun};
use metrilark_storage::export_store::{
    ExportBody, ExportKey, ExportObjectKey, ExportObjects, ExportPrefix, ExportStoreError,
    StoreFuture, StoredObject, read_range,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tracing::instrument::WithSubscriber;
use uuid::Uuid;

type Hook = Box<dyn FnOnce() + Send>;
type EveryJob = Box<dyn Fn(&RunningExport) + Send + Sync>;

/// The `exports` bucket in memory; `on_put` runs once, before the next PUT lands.
#[derive(Default)]
pub(super) struct Bucket {
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
    on_put: Mutex<Option<Hook>>,
}

impl std::fmt::Debug for Bucket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bucket").finish_non_exhaustive()
    }
}

impl Bucket {
    pub(super) fn keys(&self) -> Vec<String> {
        self.objects
            .lock()
            .expect("bucket")
            .keys()
            .cloned()
            .collect()
    }

    pub(super) fn object(&self, key: &ExportObjectKey) -> Option<Vec<u8>> {
        self.objects
            .lock()
            .expect("bucket")
            .get(key.as_str())
            .cloned()
    }

    fn before_put(&self, hook: impl FnOnce() + Send + 'static) {
        *self.on_put.lock().expect("hook") = Some(Box::new(hook));
    }
}

impl ExportObjects for Bucket {
    fn put<'a>(&'a self, key: &'a ExportObjectKey, body: ExportBody) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            let hook = self.on_put.lock().expect("hook").take();
            if let Some(hook) = hook {
                hook();
            }
            let bytes = match body {
                ExportBody::Bytes(bytes) => bytes,
                ExportBody::File(path) => {
                    std::fs::read(path).map_err(|_| ExportStoreError::Local)?
                }
            };
            self.objects
                .lock()
                .expect("bucket")
                .insert(key.as_str().to_owned(), bytes);
            Ok(())
        })
    }

    fn get_range<'a>(
        &'a self,
        key: &'a ExportObjectKey,
        range: Range<u64>,
    ) -> StoreFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let objects = self.objects.lock().expect("bucket");
            let object = objects
                .get(key.as_str())
                .ok_or(ExportStoreError::NotFound)?;
            let end = usize::try_from(range.end).expect("end").min(object.len());
            let start = usize::try_from(range.start).expect("start").min(end);
            Ok(object[start..end].to_vec())
        })
    }

    fn list<'a>(&'a self, prefix: &'a ExportPrefix) -> StoreFuture<'a, Vec<StoredObject>> {
        Box::pin(async move {
            Ok(self
                .objects
                .lock()
                .expect("bucket")
                .iter()
                .filter(|(key, _)| prefix.contains(key))
                .map(|(key, bytes)| StoredObject {
                    key: key.clone(),
                    size: bytes.len() as u64,
                })
                .collect())
        })
    }

    fn delete<'a>(&'a self, key: &'a ExportObjectKey) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            self.objects.lock().expect("bucket").remove(key.as_str());
            Ok(())
        })
    }

    fn delete_prefix<'a>(&'a self, prefix: &'a ExportPrefix) -> StoreFuture<'a, usize> {
        Box::pin(async move {
            let mut objects = self.objects.lock().expect("bucket");
            let before = objects.len();
            objects.retain(|key, _| !prefix.contains(key));
            Ok(before - objects.len())
        })
    }
}

/// Fixed overview answers; `on_answer` runs once when the next job asks,
/// `on_every` on every job (while it is `running`).
#[derive(Default)]
struct Answers {
    on_answer: Mutex<Option<Hook>>,
    on_every: Option<EveryJob>,
    refuse: bool,
}

impl Answers {
    fn before_answer(&self, hook: impl FnOnce() + Send + 'static) {
        *self.on_answer.lock().expect("hook") = Some(Box::new(hook));
    }
}

fn overview_answers() -> ReportAnswers {
    let metrics: Vec<Value> = EXPORT_METRICS
        .iter()
        .map(|key| json!({"key": key, "unit": "count", "value": 1, "estimate": false}))
        .collect();
    ReportAnswers {
        overview: json!({
            "generated_at": "2026-12-01T00:00:00Z",
            "freshness": {"processed_until": null, "is_complete": true},
            "metrics_v": 1,
            "data_gaps": [],
            "data": {"metrics": metrics},
        }),
        ..ReportAnswers::default()
    }
}

impl ReportSource for Answers {
    fn answers<'a>(
        &'a self,
        job: &'a RunningExport,
        request: &'a ExportRequest,
    ) -> SourceFuture<'a> {
        Box::pin(async move {
            assert_eq!(request.timezone, "Europe/Kyiv");
            if let Some(every) = &self.on_every {
                every(job);
            }
            let hook = self.on_answer.lock().expect("hook").take();
            if let Some(hook) = hook {
                hook();
            }
            if self.refuse {
                return Err(SourceError::internal("report_queue_rejected"));
            }
            Ok(overview_answers())
        })
    }
}

pub(super) struct World {
    pub(super) viewer: Member,
    pub(super) org: Uuid,
    pub(super) project: Uuid,
}

/// An organization with an owner and a viewer, and one active Kyiv project.
pub(super) fn world(app: &http::App) -> World {
    let owner = member(app, "export-job");
    let viewer = member(app, "export-job-viewer");
    let org = organization(&owner, Some(&viewer));
    let rows = psql(
        "postgres",
        &[("org", org.to_string())],
        r#"
BEGIN;
INSERT INTO public.project (organization_id,name,timezone) VALUES (:'org','Export job site','Europe/Kyiv') RETURNING id \gset
INSERT INTO public.project_settings (project_id) VALUES (:'id');
INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) VALUES (:'id','production',true),(:'id','staging',false);
COMMIT;
SELECT 'project|' || :'id';
"#,
    );
    World {
        viewer,
        org,
        project: uuid(&rows, "project"),
    }
}

/// A queued overview export of November 2026 by `requester`, `age` seconds old.
pub(super) fn queue(org: Uuid, project: Uuid, requester: Uuid, age: i64) -> Uuid {
    let rows = psql(
        "postgres",
        &[
            ("org", org.to_string()),
            ("project", project.to_string()),
            ("user", requester.to_string()),
            ("age", age.to_string()),
        ],
        r#"INSERT INTO public.export (organization_id,project_id,generation,requested_by,request,created_at)
SELECT :'org',:'project',generation,:'user',
  '{"environment":"production","from":"2026-11-01","to":"2026-11-30","timezone":"Europe/Kyiv","datasets":["overview"]}'::jsonb,
  now()-make_interval(secs => :'age')
FROM public.project WHERE id=:'project' RETURNING 'export|' || id;"#,
    );
    uuid(&rows, "export")
}

/// The row as the job left it.
pub(super) fn row(id: Uuid) -> HashMap<String, String> {
    psql(
        "postgres",
        &[("id", id.to_string())],
        r#"SELECT unnest(ARRAY['state|' || state, 'error|' || coalesce(error_code,''), 'object|' || coalesce(object_key,''),
  'keyed|' || (enc_identity IS NOT NULL), 'plain|' || coalesce(plaintext_size::text,''),
  'size|' || coalesce(size_bytes::text,''), 'week|' || coalesce((expires_at-finished_at=interval '7 days')::text,''),
  'finished|' || (finished_at IS NOT NULL)])
FROM public.export WHERE id=:'id';"#,
    )
}

pub(super) fn jobs() -> PgExportJobs {
    PgExportJobs::new(&settings("cp_api")).expect("export jobs")
}

pub(super) fn scope(orgs: &[Uuid]) -> BTreeSet<Uuid> {
    orgs.iter().copied().collect()
}

pub(super) async fn pass(jobs: &PgExportJobs, work: &FileWork, orgs: &BTreeSet<Uuid>) -> SlotRun {
    let rule = crate::authz::rule(OPERATION).expect("rule");
    jobs.run_slot(0, rule, Some(orgs), work)
        .await
        .expect("pass")
}

fn work(answers: &Arc<Answers>, bucket: &Arc<Bucket>) -> FileWork {
    FileWork::new(answers.clone(), bucket.clone())
}

pub(super) fn object_key(world: &World, id: Uuid) -> ExportObjectKey {
    ExportObjectKey::new(world.org, world.project, id)
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_job_sets_expires_at_on_ready() {
    let app = app();
    let world = world(&app);
    let id = queue(world.org, world.project, world.viewer.user_id, 0);
    let (answers, bucket) = (Arc::new(Answers::default()), Arc::new(Bucket::default()));
    let work = work(&answers, &bucket);
    let orgs = scope(&[world.org]);

    let SlotRun::Ready {
        id: ready,
        finished_at,
        expires_at,
    } = pass(&jobs(), &work, &orgs).await
    else {
        panic!("not ready");
    };
    assert_eq!(ready, id);
    assert_eq!(expires_at - finished_at, chrono::TimeDelta::days(7));
    let stored = row(id);
    assert_eq!(stored["state"], "ready");
    assert_eq!(
        stored["week"], "true",
        "expires_at = finished_at + 7 days in the row"
    );
    assert_eq!(stored["keyed"], "true");
    let key = object_key(&world, id);
    assert_eq!(stored["object"], key.as_str());
    let object = bucket.object(&key).expect("object");
    assert_eq!(
        stored["size"],
        object.len().to_string(),
        "size_bytes is the stored object"
    );

    // The row's key opens the object; plaintext_size is the zip's length.
    let identity = psql(
        "postgres",
        &[("id", id.to_string())],
        "SELECT 'key|' || convert_from(enc_identity,'UTF8') FROM public.export WHERE id=:'id';",
    )["key"]
        .clone();
    let export_key = ExportKey::from_stored(identity.as_bytes()).expect("stored key");
    let plain: u64 = stored["plain"].parse().expect("plaintext size");
    let zip = read_range(
        bucket.as_ref(),
        &key,
        object.len() as u64,
        plain,
        &export_key,
        0..plain,
    )
    .await
    .expect("decrypt");
    assert!(zip.starts_with(b"PK\x03\x04"), "a zip archive");
    assert_eq!(pass(&jobs(), &work, &orgs).await, SlotRun::Idle);
}

/// Ten organizations queue two exports each, then an eleventh queues one.
/// Each organization's first export starts before any second one, the
/// eleventh starts within ten completions, and no organization runs two
/// while another waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_queue_is_fair_across_organizations() {
    let app = app();
    let worlds: Vec<World> = (0..11).map(|_| world(&app)).collect();
    let orgs: Vec<Uuid> = worlds.iter().map(|w| w.org).collect();
    for (index, world) in worlds.iter().take(10).enumerate() {
        let age = 1000 - i64::try_from(index).expect("index");
        queue(world.org, world.project, world.viewer.user_id, age);
        queue(world.org, world.project, world.viewer.user_id, age - 100);
    }
    queue(
        worlds[10].org,
        worlds[10].project,
        worlds[10].viewer.user_id,
        500,
    );

    let completions = Arc::new(AtomicUsize::new(0));
    let started: Arc<Mutex<Vec<(Uuid, usize)>>> = Arc::default();
    let violations: Arc<Mutex<Vec<Uuid>>> = Arc::default();
    let listed = format!(
        "{{{}}}",
        orgs.iter()
            .map(Uuid::to_string)
            .collect::<Vec<_>>()
            .join(",")
    );
    let answers = Arc::new(Answers {
        on_every: Some({
            let (completions, started, violations) =
                (completions.clone(), started.clone(), violations.clone());
            Box::new(move |job: &RunningExport| {
                started
                    .lock()
                    .expect("started")
                    .push((job.organization_id, completions.load(Ordering::SeqCst)));
                let rows = psql(
                    "postgres",
                    &[
                        ("org", job.organization_id.to_string()),
                        ("orgs", listed.clone()),
                    ],
                    r#"SELECT 'mine|' || count(*) FROM public.export WHERE organization_id=:'org' AND state='running';
SELECT 'waiting|' || count(*) FROM public.export WHERE organization_id<>:'org' AND organization_id=ANY(:'orgs'::uuid[]) AND state='queued';"#,
                );
                if rows["mine"] != "1" && rows["waiting"] != "0" {
                    violations
                        .lock()
                        .expect("violations")
                        .push(job.organization_id);
                }
                // Long enough for the other slot to run alongside.
                std::thread::sleep(std::time::Duration::from_millis(50));
            })
        }),
        ..Answers::default()
    });
    let bucket = Arc::new(Bucket::default());
    let work = Arc::new(work(&answers, &bucket));
    let in_scope = Arc::new(scope(&orgs));
    let exports = jobs();
    let slots = (0..2).map(|slot| {
        let (work, in_scope, exports, completions) = (
            work.clone(),
            in_scope.clone(),
            exports.clone(),
            completions.clone(),
        );
        tokio::spawn(async move {
            let rule = crate::authz::rule(OPERATION).expect("rule");
            loop {
                match exports
                    .run_slot(slot, rule, Some(&in_scope), work.as_ref())
                    .await
                    .expect("pass")
                {
                    SlotRun::Ready { .. } => {
                        completions.fetch_add(1, Ordering::SeqCst);
                    }
                    SlotRun::Idle => return,
                    other => panic!("slot {slot}: {other:?}"),
                }
            }
        })
    });
    for slot in slots.collect::<Vec<_>>() {
        slot.await.expect("slot");
    }

    let started = started.lock().expect("started").clone();
    assert_eq!(started.len(), 21);
    assert_eq!(completions.load(Ordering::SeqCst), 21);
    let first_ten: BTreeSet<Uuid> = started.iter().take(10).map(|(org, _)| *org).collect();
    assert_eq!(
        first_ten.len(),
        10,
        "every organization's first export before any second"
    );
    let eleventh = started
        .iter()
        .find(|(org, _)| *org == worlds[10].org)
        .expect("the eleventh organization ran");
    assert!(
        eleventh.1 <= 10,
        "the eleventh started after {} completions",
        eleventh.1
    );
    assert!(
        violations.lock().expect("violations").is_empty(),
        "a second slot while others waited"
    );
}

#[derive(Clone, Default)]
pub(super) struct Captured(pub(super) Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("logs").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The key goes to the row only: neither the job's logs (debug level, a ready
/// and a failed job) nor `getExport` carry it.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_key_never_in_dto_or_logs() {
    let app = app();
    let world = world(&app);
    let ready = queue(world.org, world.project, world.viewer.user_id, 10);
    let failing = queue(world.org, world.project, world.viewer.user_id, 0);
    let bucket = Arc::new(Bucket::default());
    let orgs = scope(&[world.org]);
    let logs = Captured::default();
    let sink = logs.clone();
    let subscriber = telemetry::subscriber(LogFormat::Json, Some("debug"), move || sink.clone())
        .expect("subscriber");
    let outcomes = async {
        let first = pass(
            &jobs(),
            &work(&Arc::new(Answers::default()), &bucket),
            &orgs,
        )
        .await;
        let refusing = Arc::new(Answers {
            refuse: true,
            ..Answers::default()
        });
        let second = pass(&jobs(), &work(&refusing, &bucket), &orgs).await;
        (first, second)
    }
    .with_subscriber(subscriber)
    .await;
    assert!(
        matches!(outcomes.0, SlotRun::Ready { id, .. } if id == ready),
        "{:?}",
        outcomes.0
    );
    assert_eq!(
        outcomes.1,
        SlotRun::Failed {
            id: failing,
            code: FailCode::InternalError,
            object_deleted: true
        }
    );
    let identity = psql(
        "postgres",
        &[("id", ready.to_string())],
        "SELECT 'key|' || convert_from(enc_identity,'UTF8') FROM public.export WHERE id=:'id';",
    )["key"]
        .clone();
    assert!(identity.starts_with("AGE-SECRET-KEY-PQ-1"));
    let output = String::from_utf8(logs.0.lock().expect("logs").clone()).expect("UTF8");
    assert!(output.contains("export job failed"), "{output}");
    // The cause rides in the allowlisted `error` field, not a redacted one.
    assert!(
        output.lines().any(|line| {
            let event: Value = serde_json::from_str(line).expect("JSON log");
            event["code"] == "internal_error" && event["error"] == "report_queue_rejected"
        }),
        "{output}"
    );
    assert!(!output.contains("[redacted]"), "{output}");
    assert!(!output.contains("AGE-SECRET-KEY"), "{output}");
    assert!(!output.contains(&identity[20..60]), "{output}");

    let (router, _) = http::router(app);
    let path = format!(
        "/api/v1/orgs/{}/exports/{}",
        dto::typeid("org", world.org),
        dto::typeid("exp", ready)
    );
    let (status, body) = get(&router, &world.viewer, &path).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body["state"], "ready");
    assert_eq!(
        body["size_bytes"].as_u64().map(|s| s.to_string()),
        Some(row(ready)["plain"].clone())
    );
    let text = body.to_string();
    assert!(
        !text.contains("AGE-SECRET-KEY") && !text.contains("enc_identity"),
        "{text}"
    );
}

/// A row another transaction failed during the PUT (a property deletion) and
/// a project that entered deletion before it: neither is published, and no
/// object stays.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_job_does_not_publish_failed_or_deleting() {
    let app = app();
    let world = world(&app);
    let orgs = scope(&[world.org]);
    let (answers, bucket) = (Arc::new(Answers::default()), Arc::new(Bucket::default()));
    let work = work(&answers, &bucket);

    let purged = queue(world.org, world.project, world.viewer.user_id, 10);
    bucket.before_put(move || {
        psql(
            "postgres",
            &[("id", purged.to_string())],
            "UPDATE public.export SET state='failed',error_code='property_deleted',finished_at=now() WHERE id=:'id';",
        );
    });
    assert_eq!(
        pass(&jobs(), &work, &orgs).await,
        SlotRun::Gone {
            id: purged,
            object_deleted: true
        }
    );
    let stored = row(purged);
    assert_eq!(
        (stored["state"].as_str(), stored["error"].as_str()),
        ("failed", "property_deleted")
    );
    assert_eq!(
        (stored["keyed"].as_str(), stored["object"].as_str()),
        ("false", "")
    );
    assert!(bucket.keys().is_empty(), "{:?}", bucket.keys());

    let deleting = queue(world.org, world.project, world.viewer.user_id, 0);
    let project = world.project;
    answers.before_answer(move || {
        psql(
            "postgres",
            &[("project", project.to_string())],
            "UPDATE public.project SET lifecycle_state='deleting.scheduled' WHERE id=:'project';",
        );
    });
    assert_eq!(
        pass(&jobs(), &work, &orgs).await,
        SlotRun::Failed {
            id: deleting,
            code: FailCode::EntityDeleted,
            object_deleted: true
        }
    );
    let stored = row(deleting);
    assert_eq!(
        (stored["state"].as_str(), stored["error"].as_str()),
        ("failed", "entity_deleted")
    );
    assert_eq!(stored["keyed"], "false");
    assert!(bucket.keys().is_empty(), "{:?}", bucket.keys());
}

/// The cap is checked before anything is encrypted or stored (the real cap
/// is 1 GiB; the test lowers it): `failed` `too_large`, no object, the metric.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_over_1gib_fails_too_large_and_deletes_object() {
    let app = app();
    let world = world(&app);
    let id = queue(world.org, world.project, world.viewer.user_id, 0);
    let (answers, bucket) = (Arc::new(Answers::default()), Arc::new(Bucket::default()));
    let work = work(&answers, &bucket).with_size_cap(100);

    let outcome = pass(&jobs(), &work, &scope(&[world.org])).await;
    assert_eq!(
        outcome,
        SlotRun::Failed {
            id,
            code: FailCode::TooLarge,
            object_deleted: true
        }
    );
    let stored = row(id);
    assert_eq!(
        (stored["state"].as_str(), stored["error"].as_str()),
        ("failed", "too_large")
    );
    assert_eq!(
        (stored["object"].as_str(), stored["keyed"].as_str()),
        ("", "false")
    );
    assert!(bucket.keys().is_empty());

    let recorder = metrilark_server::metrics::recorder_builder()
        .expect("recorder")
        .build_recorder();
    let handle = recorder.handle();
    {
        let _local = metrics::set_default_local_recorder(&recorder);
        report(&Ok(outcome));
    }
    assert!(
        handle
            .render()
            .lines()
            .any(|line| line == format!("{EXPORT_SIZE_CAP_TOTAL} 1")),
        "{}",
        handle.render()
    );
}

/// A requester removed from the organization: refused before `running`, and
/// refused at `ready` when the removal lands during the PUT.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_job_refuses_a_removed_requester() {
    let app = app();
    let world = world(&app);
    let orgs = scope(&[world.org]);
    let (answers, bucket) = (Arc::new(Answers::default()), Arc::new(Bucket::default()));
    let work = work(&answers, &bucket);
    let removal = format!(
        "DELETE FROM public.membership WHERE organization_id='{}' AND user_id='{}';",
        world.org, world.viewer.user_id
    );
    let readd = format!(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ('{}','{}','viewer');",
        world.org, world.viewer.user_id
    );

    let queued = queue(world.org, world.project, world.viewer.user_id, 10);
    psql("postgres", &[], &removal);
    assert_eq!(
        pass(&jobs(), &work, &orgs).await,
        SlotRun::Failed {
            id: queued,
            code: FailCode::EntityDeleted,
            object_deleted: true
        }
    );
    let stored = row(queued);
    assert_eq!(
        (stored["state"].as_str(), stored["error"].as_str()),
        ("failed", "entity_deleted")
    );
    assert_eq!(stored["object"], "", "never reached running");

    psql("postgres", &[], &readd);
    let running = queue(world.org, world.project, world.viewer.user_id, 0);
    bucket.before_put(move || {
        psql("postgres", &[], &removal);
    });
    assert_eq!(
        pass(&jobs(), &work, &orgs).await,
        SlotRun::Failed {
            id: running,
            code: FailCode::EntityDeleted,
            object_deleted: true
        }
    );
    let stored = row(running);
    assert_eq!(
        (stored["state"].as_str(), stored["keyed"].as_str()),
        ("failed", "false")
    );
    assert!(bucket.keys().is_empty(), "{:?}", bucket.keys());
}

/// A project placed on hold while its export is stored is not published.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_job_refuses_a_held_project() {
    let app = app();
    let world = world(&app);
    let (answers, bucket) = (Arc::new(Answers::default()), Arc::new(Bucket::default()));
    let work = work(&answers, &bucket);
    let id = queue(world.org, world.project, world.viewer.user_id, 0);
    let (org, project) = (world.org, world.project);
    bucket.before_put(move || {
        psql(
            "postgres",
            &[("org", org.to_string()), ("project", project.to_string())],
            "INSERT INTO public.registry_hold (registry_seq,kind,organization_id,project_id,held_at) VALUES (nextval('public.deletion_registry_seq'),'project',:'org',:'project',now());",
        );
    });
    assert_eq!(
        pass(&jobs(), &work, &scope(&[world.org])).await,
        SlotRun::Failed {
            id,
            code: FailCode::EntityDeleted,
            object_deleted: true
        }
    );
    let stored = row(id);
    assert_eq!(
        (stored["state"].as_str(), stored["error"].as_str()),
        ("failed", "entity_deleted")
    );
    assert_eq!(
        (stored["keyed"].as_str(), stored["object"].as_str()),
        ("false", "")
    );
    assert!(bucket.keys().is_empty(), "{:?}", bucket.keys());
}

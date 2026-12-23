//! The export job's report source and background work against the task
//! PostgreSQL of auth_ci.py (4-06 S11b), under real `cp_api` grants: the
//! reads without a session admit no more than the routes do, the slots never
//! crowd out another organization's report, and a job left `running` by a
//! stopped API is failed. ClickHouse is not needed: every refusal here comes
//! before the first ClickHouse read.
use super::job::{ExportRequest, FileWork, OPERATION, ReportSource, SourceError, SourceFuture};
use super::job_tests::{Bucket, World, jobs, object_key, pass, queue, row, scope, world};
use crate::reports::ExportReports;
use crate::tenancy::usage_fixture::{app, get, psql};
use crate::{dto, http};
use axum::http::StatusCode;
use metrilark_query::export::{EXPORT_METRICS, ReportAnswers};
use metrilark_storage::export::{FailCode, RunningExport, SlotRun};
use metrilark_storage::export_store::{ExportBody, ExportObjects};
use metrilark_storage::projects::{ProjectError, ReportReader};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::watch;
use uuid::Uuid;

type Hook = Box<dyn Fn() + Send + Sync>;

/// The real source, after `before` ran: a change that lands while the job
/// is building, between the claim and the first report read.
struct Racing {
    inner: ExportReports,
    before: Hook,
}

impl ReportSource for Racing {
    fn answers<'a>(
        &'a self,
        job: &'a RunningExport,
        request: &'a ExportRequest,
    ) -> SourceFuture<'a> {
        (self.before)();
        self.inner.answers(job, request)
    }
}

fn racing(app: &http::App, before: impl Fn() + Send + Sync + 'static) -> FileWork {
    FileWork::new(
        Arc::new(Racing {
            inner: ExportReports::new(app.clone()),
            before: Box::new(before),
        }),
        Arc::new(Bucket::default()),
    )
}

fn failed_with(id: Uuid, code: &str) {
    let stored = row(id);
    assert_eq!(
        (stored["state"].as_str(), stored["error"].as_str()),
        ("failed", code)
    );
    assert_eq!(stored["keyed"], "false");
}

/// A requester removed from the organization while the job runs: the report
/// reads refuse it, as the route refuses a member that left.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_reports_refuse_a_requester_removed_while_running() {
    let app = app();
    let world = world(&app);
    let id = queue(world.org, world.project, world.viewer.user_id, 0);
    let removal = format!(
        "DELETE FROM public.membership WHERE organization_id='{}' AND user_id='{}';",
        world.org, world.viewer.user_id
    );
    let work = racing(&app, move || {
        psql("postgres", &[], &removal);
    });
    assert_eq!(
        pass(&jobs(), &work, &scope(&[world.org])).await,
        SlotRun::Failed {
            id,
            code: FailCode::EntityDeleted,
            object_deleted: true
        }
    );
    failed_with(id, "entity_deleted");
}

/// A requester whose account is held while the job runs: `account_deleted`.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_reports_refuse_a_requester_deactivated_while_running() {
    let app = app();
    let world = world(&app);
    let id = queue(world.org, world.project, world.viewer.user_id, 0);
    let user = world.viewer.user_id;
    let work = racing(&app, move || {
        psql(
            "postgres",
            &[("user", user.to_string())],
            "UPDATE public.\"user\" SET state='deleted' WHERE id=:'user';",
        );
    });
    assert_eq!(
        pass(&jobs(), &work, &scope(&[world.org])).await,
        SlotRun::Failed {
            id,
            code: FailCode::AccountDeleted,
            object_deleted: true
        }
    );
    failed_with(id, "account_deleted");
}

/// A project placed on hold while the job runs: the reads refuse it.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_reports_refuse_a_project_held_while_running() {
    let app = app();
    let world = world(&app);
    let id = queue(world.org, world.project, world.viewer.user_id, 0);
    let (org, project) = (world.org, world.project);
    let work = racing(&app, move || {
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
    failed_with(id, "entity_deleted");
}

/// A filter of the job whose key the registry no longer allows is refused by
/// the reports' own check (`filter_not_allowed`), not read.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_reports_refuse_a_filter_the_reports_refuse() {
    let app = app();
    let world = world(&app);
    let id = queue(world.org, world.project, world.viewer.user_id, 0);
    psql(
        "postgres",
        &[
            ("id", id.to_string()),
            ("project", world.project.to_string()),
        ],
        r#"
BEGIN;
INSERT INTO public.property_key_registry
    (project_id,key,status,events_7d,max_daily_cardinality,probable_identifier,high_cardinality,redacted_values_7d,first_seen_on,last_seen_on)
VALUES (:'project','coupon','denied',100,57,false,false,0,'2026-10-20','2026-11-10');
UPDATE public.export SET request=request || '{"filters":["prop:coupon:is:x"]}'::jsonb WHERE id=:'id';
COMMIT;
"#,
    );
    let job = RunningExport {
        id,
        organization_id: world.org,
        project_id: world.project,
        requested_by: world.viewer.user_id,
        generation: 1,
        request: json!({}),
        created_at: chrono::Utc::now(),
    };
    let request = ExportRequest::parse(&json!({
        "environment": "production", "from": "2026-11-01", "to": "2026-11-30",
        "timezone": "Europe/Kyiv", "filters": ["prop:coupon:is:x"], "datasets": ["overview"],
    }))
    .expect("request");
    let refused = ExportReports::new(app.clone())
        .answers(&job, &request)
        .await
        .expect_err("refused");
    assert_eq!(
        refused,
        SourceError {
            cause: "filter_not_allowed",
            code: FailCode::InternalError
        }
    );
}

fn live_query_ch() -> metrilark_storage::clickhouse::AnalyticsHttp {
    let url = std::env::var("METRILARK__CLICKHOUSE_QUERY__URL").unwrap_or_default();
    assert!(
        !url.is_empty() && !url.contains("127.0.0.1:1"),
        "live CH required: METRILARK__CLICKHOUSE_QUERY__* must point at compose query_ro"
    );
    let settings = metrilark_core::config::Settings::load().expect("settings");
    metrilark_storage::clickhouse::client_with_timeouts_named(
        &settings.clickhouse_query,
        "clickhouse_query",
        None,
    )
    .expect("query_ro client")
}

/// Every dataset of a job from the live report assembly: the archive's files
/// in the contract's order, the property keys `allowed` and not probable
/// identifiers only.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles, psql, and live query_ro ClickHouse"]
async fn export_reports_answer_every_dataset_from_live_reports() {
    let mut app = app();
    app.query_ch = Some(live_query_ch());
    let world = world(&app);
    psql(
        "postgres",
        &[("project", world.project.to_string())],
        r#"
INSERT INTO public.property_key_registry
    (project_id,key,status,events_7d,max_daily_cardinality,probable_identifier,high_cardinality,redacted_values_7d,first_seen_on,last_seen_on)
VALUES
    (:'project','plan','allowed',100,4,false,false,0,'2026-10-20','2026-11-10'),
    (:'project','session_hash','allowed',100,8120,true,false,3,'2026-10-20','2026-11-10'),
    (:'project','coupon','denied',100,57,false,false,0,'2026-10-20','2026-11-10');
"#,
    );
    let today = chrono::Utc::now().date_naive();
    let (from, to) = (today - chrono::Days::new(30), today - chrono::Days::new(1));
    let request = ExportRequest::parse(&json!({
        "environment": "production", "from": from.to_string(), "to": to.to_string(),
        "timezone": "Europe/Kyiv",
        "datasets": ["overview", "timeseries_day", "breakdowns", "goals"],
    }))
    .expect("request");
    let job = RunningExport {
        id: Uuid::new_v4(),
        organization_id: world.org,
        project_id: world.project,
        requested_by: world.viewer.user_id,
        generation: 1,
        request: json!({}),
        created_at: chrono::Utc::now(),
    };
    let answers = ExportReports::new(app.clone())
        .answers(&job, &request)
        .await
        .expect("answers");
    let (export_id, project_id) = (
        dto::typeid("exp", job.id),
        dto::typeid("prj", world.project),
    );
    let files = metrilark_query::export::compose(
        &metrilark_query::export::ExportJob {
            export_id: &export_id,
            project_id: &project_id,
            environment: &request.environment,
            period: request.period,
            timezone: &request.timezone,
            filters: &request.filters,
            datasets: &request.datasets,
        },
        &answers,
    )
    .expect("the answers have the operations' shapes");
    let names: Vec<String> = files.into_iter().map(|file| file.name).collect();
    let builtins = metrilark_query::builtin_dimensions()
        .into_iter()
        .map(|info| format!("breakdown_{}.csv", info.dimension));
    let expected: Vec<String> = [
        "meta.csv",
        "data_gaps.csv",
        "overview.csv",
        "timeseries_day.csv",
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(builtins)
    .chain(["breakdown_prop_plan.csv".to_owned(), "goals.csv".to_owned()])
    .collect();
    assert_eq!(names, expected);
}

/// The reader of a job reads its own project only: another project of the
/// same organization, or the project under another organization, is not found.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_reports_read_only_the_jobs_project() {
    let app = app();
    let world = world(&app);
    let other = psql(
        "postgres",
        &[("org", world.org.to_string())],
        r#"INSERT INTO public.project (organization_id,name,timezone) VALUES (:'org','Other site','Europe/Kyiv') RETURNING 'project|' || id;"#,
    );
    let other = crate::tenancy::usage_fixture::uuid(&other, "project");
    let job = RunningExport {
        id: Uuid::new_v4(),
        organization_id: world.org,
        project_id: world.project,
        requested_by: world.viewer.user_id,
        generation: 1,
        request: json!({}),
        created_at: chrono::Utc::now(),
    };
    let reader = job.reader();
    let rule = crate::authz::rule("getOverviewReport").expect("rule");
    let projects = app.auth.projects();
    let read = |org: Uuid, project: Uuid| {
        let projects = projects.clone();
        let reader = reader.clone();
        async move {
            projects
                .get_project(ReportReader::Export(&reader), rule, org, project)
                .await
        }
    };
    assert!(read(world.org, world.project).await.is_ok());
    assert!(matches!(
        read(world.org, other).await,
        Err(ProjectError::NotFound)
    ));
    let elsewhere = super::job_tests::world(&app);
    assert!(matches!(
        read(elsewhere.org, elsewhere.project).await,
        Err(ProjectError::NotFound)
    ));
}

/// Holds a heavy report permit of the job's organization, as one report call
/// of the real source does, until the gate opens.
struct Holding {
    app: http::App,
    gate: watch::Receiver<bool>,
    holding: Arc<AtomicUsize>,
}

impl ReportSource for Holding {
    fn answers<'a>(
        &'a self,
        job: &'a RunningExport,
        _request: &'a ExportRequest,
    ) -> SourceFuture<'a> {
        Box::pin(async move {
            let _permit = self
                .app
                .report_queue
                .admit(job.organization_id, true)
                .await
                .map_err(|_| SourceError::internal("report_queue_rejected"))?;
            self.holding.fetch_add(1, Ordering::SeqCst);
            let mut gate = self.gate.clone();
            gate.wait_for(|open| *open).await.expect("gate");
            self.holding.fetch_sub(1, Ordering::SeqCst);
            Ok(overview_only())
        })
    }
}

fn overview_only() -> ReportAnswers {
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

async fn until(what: &str, done: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

/// Three organizations with two exports each, both slots busy reading:
/// a fourth organization's report is admitted at once, and so is another
/// report of an organization whose export is running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_jobs_do_not_starve_reports() {
    let app = app();
    let worlds: Vec<World> = (0..4).map(|_| world(&app)).collect();
    let exporting: Vec<Uuid> = worlds.iter().take(3).map(|w| w.org).collect();
    let mut queued = Vec::new();
    for world in worlds.iter().take(3) {
        queued.push(queue(world.org, world.project, world.viewer.user_id, 20));
        queued.push(queue(world.org, world.project, world.viewer.user_id, 10));
    }
    let (open, gate) = watch::channel(false);
    let holding = Arc::new(AtomicUsize::new(0));
    let work = Arc::new(FileWork::new(
        Arc::new(Holding {
            app: app.clone(),
            gate,
            holding: holding.clone(),
        }),
        Arc::new(Bucket::default()),
    ));
    let in_scope = Arc::new(scope(&exporting));
    let exports = jobs();
    let slots: Vec<_> = (0..2)
        .map(|slot| {
            let (work, in_scope, exports) = (work.clone(), in_scope.clone(), exports.clone());
            tokio::spawn(async move {
                let rule = crate::authz::rule(OPERATION).expect("rule");
                let mut ready = 0;
                loop {
                    match exports
                        .run_slot(slot, rule, Some(&in_scope), work.as_ref())
                        .await
                        .expect("pass")
                    {
                        SlotRun::Ready { .. } => ready += 1,
                        SlotRun::Idle => return ready,
                        other => panic!("slot {slot}: {other:?}"),
                    }
                }
            })
        })
        .collect();
    until("both slots reading", || holding.load(Ordering::SeqCst) == 2).await;

    let fourth = &worlds[3];
    let admitted = tokio::time::timeout(
        Duration::from_secs(1),
        app.report_queue.admit(fourth.org, true),
    )
    .await
    .expect("no wait behind the exports");
    assert!(admitted.is_ok(), "a heavy report of a fourth organization");
    drop(admitted);
    let own = tokio::time::timeout(
        Duration::from_secs(1),
        app.report_queue.admit(exporting[0], false),
    )
    .await
    .expect("no wait behind its own export");
    assert!(own.is_ok(), "a report of an exporting organization");
    drop(own);
    // The route itself: whatever it answers without ClickHouse, not 429.
    let (router, _) = http::router(app.clone());
    let path = format!(
        "/api/v1/orgs/{}/projects/{}/reports/overview?environment=production&from=2026-11-01&to=2026-11-30",
        dto::typeid("org", fourth.org),
        dto::typeid("prj", fourth.project)
    );
    let owner_of_fourth = &fourth.viewer;
    let (status, body) = get(&router, owner_of_fourth, &path).await;
    assert_ne!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");

    open.send(true).expect("open");
    let mut ready = 0;
    for slot in slots {
        ready += slot.await.expect("slot");
    }
    assert_eq!(ready, 6);
    for id in queued {
        assert_eq!(row(id)["state"], "ready");
    }
}

/// A job left `running` by an API that stopped mid-job is failed with
/// `internal_error` and its object deleted, but only when no slot is held:
/// a job another slot is building stays `running`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_job_fails_orphans_of_a_stopped_api() {
    let app = app();
    let world = world(&app);
    let orgs = scope(&[world.org]);
    let bucket = Arc::new(Bucket::default());
    let (open, gate) = watch::channel(false);
    let holding = Arc::new(AtomicUsize::new(0));
    let work = Arc::new(FileWork::new(
        Arc::new(Holding {
            app: app.clone(),
            gate,
            holding: holding.clone(),
        }),
        bucket.clone(),
    ));

    let live = queue(world.org, world.project, world.viewer.user_id, 10);
    let slot = {
        let (work, orgs) = (work.clone(), orgs.clone());
        tokio::spawn(async move {
            let rule = crate::authz::rule(OPERATION).expect("rule");
            jobs()
                .run_slot(1, rule, Some(&orgs), work.as_ref())
                .await
                .expect("pass")
        })
    };
    until("the slot building", || holding.load(Ordering::SeqCst) == 1).await;
    assert_eq!(
        jobs()
            .fail_orphans(Some(&orgs), work.as_ref())
            .await
            .expect("sweep"),
        0,
        "a held slot: nothing is an orphan"
    );
    assert_eq!(row(live)["state"], "running");
    open.send(true).expect("open");
    assert!(matches!(
        slot.await.expect("slot"),
        SlotRun::Ready { id, .. } if id == live
    ));

    let orphan = queue(world.org, world.project, world.viewer.user_id, 0);
    let key = object_key(&world, orphan);
    psql(
        "postgres",
        &[("id", orphan.to_string()), ("key", key.as_str().to_owned())],
        "UPDATE public.export SET state='running',object_key=:'key' WHERE id=:'id';",
    );
    bucket
        .put(&key, ExportBody::Bytes(b"partial".to_vec()))
        .await
        .expect("partial object");
    assert_eq!(
        jobs()
            .fail_orphans(Some(&orgs), work.as_ref())
            .await
            .expect("sweep"),
        1
    );
    let stored = row(orphan);
    assert_eq!(
        (stored["state"].as_str(), stored["error"].as_str()),
        ("failed", "internal_error")
    );
    assert_eq!(stored["object"], "", "the object is gone");
    assert!(bucket.object(&key).is_none());
}

//! `createExport`, `listExports` and `getExport` over HTTP (4-06 S9) against
//! the dedicated task PostgreSQL of auth_ci.py, under real `cp_api` grants.
//! Time is the database's: rows are aged by psql, and every bound a test
//! asserts is read from the same clock before and after the request.
use crate::tenancy::usage_fixture::{Member, app, get, member, organization, psql, uuid};
use crate::{dto, http};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode},
};
use metrilark_storage::export::{CONCURRENT_RETRY_SECS, STORAGE_BUDGET_BYTES, STORAGE_RETRY_SECS};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

/// A member of `org` with `role`, added straight into the membership table.
fn joined(app: &http::App, org: Uuid, role: &str) -> Member {
    let person = member(app, role);
    psql(
        "postgres",
        &[
            ("org", org.to_string()),
            ("user", person.user_id.to_string()),
            ("role", role.to_owned()),
        ],
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES (:'org',:'user',:'role');",
    );
    person
}

/// An active project of `org` in Kyiv time with both environments.
fn project(org: Uuid) -> Uuid {
    let rows = psql(
        "postgres",
        &[("org", org.to_string())],
        r#"
BEGIN;
INSERT INTO public.project (organization_id,name,timezone) VALUES (:'org','Export site','Europe/Kyiv') RETURNING id \gset
INSERT INTO public.project_settings (project_id) VALUES (:'id');
INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) VALUES (:'id','production',true),(:'id','staging',false);
COMMIT;
SELECT 'project|' || :'id';
"#,
    );
    uuid(&rows, "project")
}

fn org_path(org: Uuid) -> String {
    format!("/api/v1/orgs/{}", dto::typeid("org", org))
}

fn create_path(org: Uuid, project: Uuid) -> String {
    format!(
        "{}/projects/{}/exports",
        org_path(org),
        dto::typeid("prj", project)
    )
}

fn job_path(org: Uuid, job: &str) -> String {
    format!("{}/exports/{job}", org_path(org))
}

/// A request over November 2026 starting on `day`: each day is its own job.
fn body(day: u32) -> Value {
    json!({
        "environment": "production",
        "from": format!("2026-11-{day:02}"),
        "to": "2026-11-30",
        "datasets": ["overview"],
    })
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl Answer {
    fn retry_after(&self) -> u64 {
        self.headers["retry-after"]
            .to_str()
            .expect("text")
            .parse()
            .expect("Retry-After is a number of seconds")
    }

    fn id(&self) -> String {
        self.body["id"].as_str().expect("job id").to_owned()
    }
}

async fn create(
    router: &axum::Router,
    caller: &Member,
    org: Uuid,
    project: Uuid,
    payload: &Value,
) -> Answer {
    let request = Request::builder()
        .method(Method::POST)
        .uri(create_path(org, project))
        .header("cookie", &caller.cookie)
        .header("origin", "http://127.0.0.1")
        .header("x-csrf-token", &caller.csrf)
        .header("content-type", "application/json")
        .body(Body::from(payload.to_string()))
        .expect("request");
    let response = router.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    Answer {
        status,
        headers,
        body: serde_json::from_slice(&bytes).expect("JSON body"),
    }
}

/// Moves every going job of `org` to `state` (`ready` gets a key, as the
/// model's CHECK wants).
fn finish_all(org: Uuid, state: &str) {
    psql(
        "postgres",
        &[("org", org.to_string()), ("state", state.to_owned())],
        r#"UPDATE public.export SET state=:'state',finished_at=now(),
  error_code=CASE WHEN :'state'='failed' THEN 'internal_error' END,
  enc_identity=CASE WHEN :'state'='ready' THEN '\x00'::bytea END,
  expires_at=CASE WHEN :'state'='ready' THEN now()+interval '7 days' END
WHERE organization_id=:'org' AND state IN ('queued','running');"#,
    );
}

fn count(org: Uuid) -> String {
    psql(
        "postgres",
        &[("org", org.to_string())],
        "SELECT 'rows|' || count(*) FROM public.export WHERE organization_id=:'org';",
    )["rows"]
        .clone()
}

/// Seconds until `created_at` of the job leaves the 24-hour window, by the
/// database clock now.
fn seconds_to_exit(job: Uuid) -> f64 {
    psql(
        "postgres",
        &[("job", job.to_string())],
        "SELECT 'left|' || extract(epoch FROM created_at+interval '24 hours'-now()) FROM public.export WHERE id=:'job';",
    )["left"]
        .parse()
        .expect("seconds")
}

fn assert_rate_limited(answer: &Answer, retry_after: u64) {
    assert_eq!(
        answer.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        answer.body
    );
    assert_eq!(answer.body["code"], "rate_limited");
    assert_eq!(answer.body["scope"], "organization", "{}", answer.body);
    assert_eq!(answer.retry_after(), retry_after);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_limit_vectors() {
    let app = app();
    let owner = member(&app, "export-limits");
    let org = organization(&owner, None);
    let site = project(org);
    let (router, _) = http::router(app);

    let first = create(&router, &owner, org, site, &body(1)).await;
    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.body);
    assert_eq!(first.body["state"], "queued");
    assert_eq!(
        first.headers["location"],
        job_path(org, &first.id()).as_str()
    );
    let repeat = create(&router, &owner, org, site, &body(1)).await;
    assert_eq!(repeat.status, StatusCode::ACCEPTED);
    assert_eq!(repeat.id(), first.id(), "a running job answers again");
    assert_eq!(count(org), "1", "a repeat spends nothing");
    let second = create(&router, &owner, org, site, &body(2)).await;
    assert_eq!(second.status, StatusCode::ACCEPTED, "{}", second.body);

    let third = create(&router, &owner, org, site, &body(3)).await;
    assert_rate_limited(&third, CONCURRENT_RETRY_SECS);
    let again = create(&router, &owner, org, site, &body(1)).await;
    assert_eq!(
        (again.status, again.id()),
        (StatusCode::ACCEPTED, first.id()),
        "a repeat passes even at the limit"
    );
    assert_eq!(count(org), "2");

    // `failed` and `ready` free their slots.
    finish_all(org, "failed");
    let third = create(&router, &owner, org, site, &body(3)).await;
    assert_eq!(third.status, StatusCode::ACCEPTED, "{}", third.body);
    finish_all(org, "ready");
    let fourth = create(&router, &owner, org, site, &body(4)).await;
    assert_eq!(fourth.status, StatusCode::ACCEPTED, "{}", fourth.body);
    let fifth = create(&router, &owner, org, site, &body(5)).await;
    assert_eq!(fifth.status, StatusCode::ACCEPTED, "{}", fifth.body);

    // One slot left, two requests at once: the organization row admits one.
    finish_all(org, "failed");
    let _going = create(&router, &owner, org, site, &body(6)).await;
    let (seventh, eighth) = (body(7), body(8));
    let (left, right) = tokio::join!(
        create(&router, &owner, org, site, &seventh),
        create(&router, &owner, org, site, &eighth),
    );
    let mut statuses = [left.status, right.status];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::ACCEPTED, StatusCode::TOO_MANY_REQUESTS],
        "{} / {}",
        left.body,
        right.body
    );
    let refused = if left.status == StatusCode::ACCEPTED {
        &right
    } else {
        &left
    };
    assert_rate_limited(refused, CONCURRENT_RETRY_SECS);
    assert_eq!(count(org), "7");

    // 13 aged rows make 20 in the rolling day; the oldest decides the wait.
    finish_all(org, "failed");
    let aged = psql(
        "postgres",
        &[
            ("org", org.to_string()),
            ("project", site.to_string()),
            ("user", owner.user_id.to_string()),
        ],
        r#"
INSERT INTO public.export (organization_id,project_id,generation,requested_by,state,error_code,request,created_at,finished_at)
SELECT :'org',:'project',1,:'user','failed','internal_error','{}'::jsonb,
       now()-interval '23 hours'+make_interval(mins=>g),now()
FROM generate_series(0,12) AS g;
SELECT 'oldest|' || id FROM public.export WHERE organization_id=:'org' ORDER BY created_at LIMIT 1;
"#,
    );
    let oldest = uuid(&aged, "oldest");
    let before = seconds_to_exit(oldest);
    let twenty_first = create(&router, &owner, org, site, &body(9)).await;
    let after = seconds_to_exit(oldest);
    assert_eq!(twenty_first.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(twenty_first.body["scope"], "organization");
    let retry = twenty_first.retry_after() as f64;
    assert!(
        after.ceil() <= retry && retry <= before.ceil(),
        "Retry-After {retry} outside [{after}, {before}]"
    );
    assert!(retry > 3000.0 && retry <= 3600.0, "about an hour: {retry}");

    // Past 24 hours a row no longer counts.
    psql(
        "postgres",
        &[("job", oldest.to_string())],
        "UPDATE public.export SET created_at=now()-interval '24 hours 1 minute' WHERE id=:'job';",
    );
    let fits = create(&router, &owner, org, site, &body(9)).await;
    assert_eq!(fits.status, StatusCode::ACCEPTED, "{}", fits.body);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_routes_admit_matrix() {
    let app = app();
    let owner = member(&app, "export-owner");
    let org = organization(&owner, None);
    let admin = joined(&app, org, "admin");
    let viewer = joined(&app, org, "viewer");
    let site = project(org);
    let other_org = organization(&owner, None);
    let other_site = project(other_org);
    let stranger = member(&app, "export-stranger");
    let (router, _) = http::router(app);

    // x-required-role viewer: every role starts, lists and reads its own job.
    let mut jobs = Vec::new();
    for (index, caller) in [&owner, &admin, &viewer].into_iter().enumerate() {
        let day = u32::try_from(index).expect("small") + 1;
        let created = create(&router, caller, org, site, &body(day)).await;
        assert_eq!(created.status, StatusCode::ACCEPTED, "{}", created.body);
        finish_all(org, "failed");
        let (status, own) = get(&router, caller, &job_path(org, &created.id())).await;
        assert_eq!(status, StatusCode::OK, "{own}");
        assert_eq!(own["state"], "failed");
        assert_eq!(own["error_code"], "internal_error");
        let (status, list) = get(&router, caller, &format!("{}/exports", org_path(org))).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let ids: Vec<&str> = list["items"]
            .as_array()
            .expect("items")
            .iter()
            .filter_map(|job| job["id"].as_str())
            .collect();
        assert_eq!(ids, [created.id().as_str()], "only the caller's own jobs");
        assert_eq!(list["next_cursor"], Value::Null);
        jobs.push(created.id());
    }
    // A colleague's job of the same organization is missing, like none.
    for missing in [
        jobs[0].clone(),
        dto::typeid("exp", Uuid::new_v4()),
        "exp_bad".into(),
    ] {
        let (status, body) = get(&router, &viewer, &job_path(org, &missing)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}: {body}");
    }
    // A job of another organization under this one's path is missing too.
    let foreign = create(&router, &owner, other_org, other_site, &body(1)).await;
    assert_eq!(foreign.status, StatusCode::ACCEPTED, "{}", foreign.body);
    let (status, _) = get(&router, &owner, &job_path(org, &foreign.id())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // A project of another organization is missing under this one.
    // The object check comes before the body: an empty body changes nothing.
    for payload in [body(2), json!({})] {
        let crossed = create(&router, &owner, org, other_site, &payload).await;
        assert_eq!(crossed.status, StatusCode::NOT_FOUND, "{}", crossed.body);
    }

    let deleting = organization(&owner, None);
    let deleting_site = project(deleting);
    let deleted = organization(&owner, None);
    let deleted_site = project(deleted);
    let doomed = joined_viewer(deleting, deleted, &viewer);
    psql(
        "postgres",
        &[
            ("deleting", deleting.to_string()),
            ("deleted", deleted.to_string()),
        ],
        r#"
UPDATE public.organization SET lifecycle_state='deleting.fenced',deletion_requested_at=now(),fenced_at=now() WHERE id=:'deleting';
UPDATE public.organization SET lifecycle_state='deleted',name=NULL,deletion_requested_at=now(),fenced_at=now(),deleted_at=now() WHERE id=:'deleted';
"#,
    );
    // A non-member learns nothing of the state; a deleted organization is
    // foreign to its former members too: one 403 `not_member`.
    let mut baseline: Option<Value> = None;
    let cases = [
        (&stranger, org, site),
        (&stranger, deleting, deleting_site),
        (&stranger, deleted, deleted_site),
        (doomed, deleted, deleted_site),
    ];
    for (caller, target, target_site) in cases {
        for answer in all_routes(&router, caller, target, target_site, &jobs[2]).await {
            assert_eq!(answer.0, StatusCode::FORBIDDEN, "{target}: {}", answer.1);
            let mut body = answer.1;
            body.as_object_mut().expect("error").remove("request_id");
            assert_eq!(body["code"], "not_member");
            match &baseline {
                Some(expected) => assert_eq!(&body, expected),
                None => baseline = Some(body),
            }
        }
    }
    // A member of an organization in deletion is told so.
    for (status, body) in all_routes(&router, doomed, deleting, deleting_site, &jobs[2]).await {
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "organization_deleting");
    }
    // A project in deletion refuses a new export.
    psql(
        "postgres",
        &[("project", site.to_string())],
        "UPDATE public.project SET lifecycle_state='deleting.fenced',deletion_requested_at=now(),fenced_at=now() WHERE id=:'project';",
    );
    let fenced = create(&router, &viewer, org, site, &body(9)).await;
    assert_eq!(fenced.status, StatusCode::CONFLICT, "{}", fenced.body);
    assert_eq!(fenced.body["code"], "project_deleting");
}

/// `viewer` joins `deleting` and `deleted` before their state changes.
fn joined_viewer(deleting: Uuid, deleted: Uuid, viewer: &Member) -> &Member {
    for org in [deleting, deleted] {
        psql(
            "postgres",
            &[
                ("org", org.to_string()),
                ("user", viewer.user_id.to_string()),
            ],
            "INSERT INTO public.membership (organization_id,user_id,role) VALUES (:'org',:'user','viewer');",
        );
    }
    viewer
}

/// The three export routes of `org` as `caller`, each with its JSON answer.
async fn all_routes(
    router: &axum::Router,
    caller: &Member,
    org: Uuid,
    site: Uuid,
    job: &str,
) -> Vec<(StatusCode, Value)> {
    let created = create(router, caller, org, site, &body(20)).await;
    let listed = get(router, caller, &format!("{}/exports", org_path(org))).await;
    let read = get(router, caller, &job_path(org, job)).await;
    vec![(created.status, created.body), listed, read]
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn create_export_timezone_allowlist_alias_no_echo() {
    let app = app();
    let owner = member(&app, "export-zone");
    let org = organization(&owner, None);
    let site = project(org);
    let (router, _) = http::router(app);

    let mut payload = body(1);
    payload["timezone"] = json!("Europe/Kiev");
    let alias = create(&router, &owner, org, site, &payload).await;
    assert_eq!(alias.status, StatusCode::ACCEPTED, "{}", alias.body);
    assert_eq!(alias.body["request"]["timezone"], "Europe/Kyiv");
    let stored = psql(
        "postgres",
        &[("org", org.to_string())],
        "SELECT 'zone|' || (request->>'timezone') FROM public.export WHERE organization_id=:'org';",
    );
    assert_eq!(
        stored["zone"], "Europe/Kyiv",
        "the canonical name is stored"
    );
    // The canonical name and the project's own zone are the same request.
    payload["timezone"] = json!("Europe/Kyiv");
    let canonical = create(&router, &owner, org, site, &payload).await;
    assert_eq!(canonical.id(), alias.id());
    let implicit = create(&router, &owner, org, site, &body(1)).await;
    assert_eq!(implicit.id(), alias.id());

    for unsupported in ["Mars/Olympus_Mons", "CET", "europe/kyiv", ""] {
        payload["timezone"] = json!(unsupported);
        let refused = create(&router, &owner, org, site, &payload).await;
        assert_eq!(
            refused.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{unsupported}"
        );
        assert_eq!(refused.body["code"], "validation_failed");
        assert_eq!(
            refused.body["details"]["fields"],
            json!([{"path": "/timezone", "code": "timezone_unsupported"}])
        );
        if !unsupported.is_empty() {
            assert!(
                !refused.body.to_string().contains(unsupported),
                "the value is not echoed: {}",
                refused.body
            );
        }
    }
    assert_eq!(count(org), "1");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn create_export_range_and_floor_refusals() {
    let app = app();
    let owner = member(&app, "export-range");
    let org = organization(&owner, None);
    let site = project(org);
    let (router, _) = http::router(app);
    let period = |from: &str, to: &str, dataset: &str| json!({"environment": "staging", "from": from, "to": to, "datasets": [dataset]});

    // `to` must be earlier than `from` + 13 months.
    let long = create(
        &router,
        &owner,
        org,
        site,
        &period("2025-10-01", "2026-11-01", "overview"),
    )
    .await;
    assert_eq!(
        long.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        long.body
    );
    assert_eq!(long.body["code"], "range_too_large");
    assert_eq!(
        long.body["details"]["allowed_period"],
        json!({"from": "2025-10-02", "to": "2026-11-01", "max_days": 396})
    );
    let longest = create(
        &router,
        &owner,
        org,
        site,
        &period("2025-10-02", "2026-11-01", "overview"),
    )
    .await;
    assert_eq!(longest.status, StatusCode::ACCEPTED, "{}", longest.body);
    finish_all(org, "failed");

    psql(
        "postgres",
        &[("project", site.to_string())],
        "UPDATE public.project SET agg_floor_date='2026-06-01',raw_floor_date='2026-09-01' WHERE id=:'project';",
    );
    let history = create(
        &router,
        &owner,
        org,
        site,
        &period("2026-05-01", "2026-11-30", "overview"),
    )
    .await;
    assert_eq!(
        history.body["code"], "history_not_retained",
        "{}",
        history.body
    );
    assert_eq!(
        history.body["details"]["allowed_period"]["from"],
        "2026-06-01"
    );
    let gone = create(
        &router,
        &owner,
        org,
        site,
        &period("2026-01-01", "2026-05-31", "overview"),
    )
    .await;
    assert_eq!(gone.body["code"], "history_not_retained");
    assert!(
        gone.body.get("details").is_none_or(Value::is_null),
        "{}",
        gone.body
    );
    let raw = create(
        &router,
        &owner,
        org,
        site,
        &period("2026-08-01", "2026-11-30", "goals"),
    )
    .await;
    assert_eq!(raw.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(raw.body["code"], "raw_not_retained", "{}", raw.body);
    assert_eq!(raw.body["details"]["allowed_period"]["from"], "2026-09-01");
    let mut filtered = period("2026-08-01", "2026-11-30", "overview");
    filtered["filters"] = json!(["path:contains:/blog", "browser:is:Firefox"]);
    let filtered = create(&router, &owner, org, site, &filtered).await;
    assert_eq!(
        filtered.body["code"], "raw_not_retained",
        "{}",
        filtered.body
    );
    let aggregates = create(
        &router,
        &owner,
        org,
        site,
        &period("2026-08-01", "2026-11-30", "breakdowns"),
    )
    .await;
    assert_eq!(
        aggregates.status,
        StatusCode::ACCEPTED,
        "{}",
        aggregates.body
    );

    let today = psql(
        "postgres",
        &[],
        "SELECT 'future|' || ((now() AT TIME ZONE 'Europe/Kyiv')::date+1);",
    );
    let future = &today["future"];
    let ahead = create(
        &router,
        &owner,
        org,
        site,
        &period(future, future, "overview"),
    )
    .await;
    assert_eq!(
        ahead.body["details"]["fields"],
        json!([{"path": "/from", "code": "period_in_future"}])
    );
    let reversed = create(
        &router,
        &owner,
        org,
        site,
        &period("2026-11-02", "2026-11-01", "overview"),
    )
    .await;
    assert_eq!(
        reversed.body["details"]["fields"],
        json!([{"path": "/from", "code": "from_after_to"}])
    );

    // After a restore and before step 16 reports, exports included, wait.
    let _pause = Pause::reports();
    let restoring = create(
        &router,
        &owner,
        org,
        site,
        &period("2026-11-01", "2026-11-30", "overview"),
    )
    .await;
    assert_eq!(restoring.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(restoring.body["code"], "reports_restoring");
    assert!(restoring.retry_after() >= 1);
}

/// A `reports` restore pause, lifted however the test ends.
struct Pause;
impl Pause {
    fn reports() -> Self {
        psql(
            "postgres",
            &[],
            "INSERT INTO public.maintenance_pause (job,reason) VALUES ('reports','export test');",
        );
        Self
    }
}
impl Drop for Pause {
    fn drop(&mut self) {
        psql(
            "postgres",
            &[],
            "DELETE FROM public.maintenance_pause WHERE job='reports' AND reason='export test';",
        );
    }
}

/// Stored export bytes of the whole service, lifted however the test ends.
struct Stored(Uuid);
impl Stored {
    /// A stored object of `size` bytes in `org`'s project `site`.
    fn object(org: Uuid, site: Uuid, user: Uuid, size: i64) -> Self {
        let rows = psql(
            "postgres",
            &[
                ("org", org.to_string()),
                ("project", site.to_string()),
                ("user", user.to_string()),
                ("size", size.to_string()),
            ],
            r#"
INSERT INTO public.export (organization_id,project_id,generation,requested_by,state,request,object_key,plaintext_size,size_bytes,created_at,finished_at,expires_at)
VALUES (:'org',:'project',1,:'user','expired','{}'::jsonb,'exports/budget-test.age',:'size',:'size',now()-interval '8 days',now()-interval '8 days',now()-interval '1 day')
RETURNING id \gset
SELECT 'stored|' || :'id';
"#,
        );
        Self(uuid(&rows, "stored"))
    }

    fn resize(&self, size: i64) {
        psql(
            "postgres",
            &[("id", self.0.to_string()), ("size", size.to_string())],
            "UPDATE public.export SET size_bytes=:'size' WHERE id=:'id';",
        );
    }
}
impl Drop for Stored {
    fn drop(&mut self) {
        psql(
            "postgres",
            &[("id", self.0.to_string())],
            "DELETE FROM public.export WHERE id=:'id';",
        );
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn create_export_refused_over_20gb_budget() {
    let app = app();
    let owner = member(&app, "export-budget");
    let org = organization(&owner, None);
    let site = project(org);
    let (router, _) = http::router(app);
    let others: i64 = psql(
        "postgres",
        &[],
        "SELECT 'stored|' || coalesce(sum(size_bytes),0) FROM public.export WHERE object_key IS NOT NULL;",
    )["stored"]
        .parse()
        .expect("bytes");
    assert!(
        others < STORAGE_BUDGET_BYTES,
        "the fixture database starts under budget"
    );

    // Exactly the budget still fits: the refusal is «more than 20 GB».
    let stored = Stored::object(org, site, owner.user_id, STORAGE_BUDGET_BYTES - others);
    let fits = create(&router, &owner, org, site, &body(1)).await;
    assert_eq!(fits.status, StatusCode::ACCEPTED, "{}", fits.body);

    stored.resize(STORAGE_BUDGET_BYTES - others + 1);
    let full = create(&router, &owner, org, site, &body(2)).await;
    assert_eq!(
        full.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        full.body
    );
    assert_eq!(full.body["code"], "temporarily_unavailable");
    assert_eq!(full.retry_after(), STORAGE_RETRY_SECS);
    assert_eq!(count(org), "2", "no job is created");
    // The running job is still answered: a repeat creates nothing.
    let repeat = create(&router, &owner, org, site, &body(1)).await;
    assert_eq!(
        (repeat.status, repeat.id()),
        (StatusCode::ACCEPTED, fits.id())
    );

    drop(stored);
    let freed = create(&router, &owner, org, site, &body(2)).await;
    assert_eq!(freed.status, StatusCode::ACCEPTED, "{}", freed.body);
}

/// The registry check of the reports (`filter_not_allowed`) on the body's
/// filters: deleted, held, excluded, denied and probable-identifier keys are
/// refused at `/filters/{index}` after the period checks; an allowed key and
/// a key the registry does not know yet make a job.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn create_export_refuses_filters_the_reports_refuse() {
    let app = app();
    let owner = member(&app, "export-filters");
    let org = organization(&owner, None);
    let site = project(org);
    psql(
        "postgres",
        &[("org", org.to_string()), ("project", site.to_string())],
        r#"
BEGIN;
INSERT INTO public.property_key_registry
    (project_id,key,status,events_7d,max_daily_cardinality,probable_identifier,high_cardinality,redacted_values_7d,first_seen_on,last_seen_on)
VALUES
    (:'project','plan','allowed',100,4,false,false,0,'2026-10-20','2026-11-10'),
    (:'project','session_hash','allowed',100,8120,true,false,3,'2026-10-20','2026-11-10'),
    (:'project','utm_variant','excluded',100,142000,false,true,0,'2026-10-20','2026-11-10'),
    (:'project','coupon','denied',100,57,false,false,0,'2026-10-20','2026-11-10'),
    (:'project','held_key','allowed',100,3,false,false,0,'2026-10-20','2026-11-10');
INSERT INTO public.registry_hold (registry_seq,kind,organization_id,project_id,key_name)
VALUES (nextval('public.deletion_registry_seq'),'property_key',:'org',:'project','held_key');
SET LOCAL ROLE cp_owner;
INSERT INTO public.property_key_registry
    (project_id,key,status,events_7d,max_daily_cardinality,first_seen_on,last_seen_on)
VALUES (:'project','gone','deleted',0,0,'2026-10-20','2026-11-10');
COMMIT;
"#,
    );
    let (router, _) = http::router(app);
    let with_filters = |filters: &[&str]| {
        let mut payload = body(1);
        payload["filters"] = json!(filters);
        payload
    };
    for key in ["session_hash", "utm_variant", "coupon", "gone", "held_key"] {
        let filter = format!("prop:{key}:is:x");
        let refused = create(
            &router,
            &owner,
            org,
            site,
            &with_filters(&["path:is:/", &filter]),
        )
        .await;
        assert_eq!(
            refused.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{key}: {}",
            refused.body
        );
        assert_eq!(refused.body["code"], "filter_not_allowed", "{key}");
        assert_eq!(
            refused.body["details"]["fields"][0],
            json!({"path": "/filters/1", "code": "not_allowed"}),
            "{key}"
        );
    }
    // The period is checked first, as in `ReportError`.
    let mut backwards = with_filters(&["prop:coupon:is:x"]);
    backwards["to"] = json!("2026-10-01");
    let backwards = create(&router, &owner, org, site, &backwards).await;
    assert_eq!(
        backwards.body["code"], "validation_failed",
        "{}",
        backwards.body
    );
    assert_eq!(count(org), "0");

    let allowed = create(
        &router,
        &owner,
        org,
        site,
        &with_filters(&["prop:plan:is:pro", "prop:unseen_yet:is:x"]),
    )
    .await;
    assert_eq!(allowed.status, StatusCode::ACCEPTED, "{}", allowed.body);
    assert_eq!(count(org), "1");
}

/// A staging export reads the staging floor from ClickHouse; with ClickHouse
/// down that is 503, but a project the caller cannot see stays 404 (the
/// schemathesis run of 081529938 got 503 for a generated project id).
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn create_export_staging_floor_outage_comes_after_the_project_check() {
    let mut app = app();
    app.query_ch = Some(
        metrilark_storage::clickhouse::AnalyticsHttp::default().with_url("http://127.0.0.1:1"),
    );
    let owner = member(&app, "export-staging-outage");
    let org = organization(&owner, None);
    let site = project(org);
    let (router, _) = http::router(app);
    let staging = json!({
        "environment": "staging", "from": "2026-11-01", "to": "2026-11-30", "datasets": ["goals"],
    });

    let missing = create(&router, &owner, org, Uuid::nil(), &staging).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);
    assert_eq!(missing.body["code"], "not_found");

    let unavailable = create(&router, &owner, org, site, &staging).await;
    assert_eq!(
        unavailable.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        unavailable.body
    );
    assert_eq!(unavailable.body["code"], "temporarily_unavailable");
    assert!(unavailable.retry_after() >= 1);
    assert_eq!(count(org), "0");
}

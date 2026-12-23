//! Fixture seeds of the report tests: registry keys, retention floors,
//! data gaps and a saved funnel.

use super::{Fixture, funnels_collection_path, psql_scalar, settings};
use crate::dto;
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use chrono::NaiveDate;
use clickhouse::Client as ClickHouseClient;
use metrilark_processing::{
    EXCLUDED_CARDINALITY, LIVE_KEY_LIMIT, ObservedPropertyKey, RegistryJobs,
};
use metrilark_storage::postgres;
use serde_json::Value;
use std::{
    io::Write,
    process::{Command, Stdio},
};
use tower::ServiceExt;

pub(super) fn seed_registry(fixture: &Fixture) {
    let org = dto::parse_id("org", &fixture.home_org).expect("home org");
    let project = dto::parse_id("prj", &fixture.project).expect("project");
    let config = settings("postgres");
    let mut child = Command::new("psql")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .args([
            "-X",
            "-qAt",
            "-h",
            &config.host,
            "-p",
            &config.port.to_string(),
            "-U",
            &config.user,
            "-d",
            &config.database,
            "-v",
            "ON_ERROR_STOP=1",
            "-v",
            &format!("org={org}"),
            "-v",
            &format!("project={project}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("psql registry client");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(
            br#"
BEGIN;
INSERT INTO public.property_key_registry
    (project_id,key,status,first_seen_on,last_seen_on,probable_identifier)
VALUES
    (:'project'::uuid,'plan','allowed','2026-11-01','2026-11-10',false),
    (:'project'::uuid,'session_hash','allowed','2026-11-01','2026-11-10',false),
    (:'project'::uuid,'held_key','allowed','2026-11-01','2026-11-10',false);
INSERT INTO public.registry_hold
    (registry_seq,kind,organization_id,project_id,key_name)
VALUES
    (nextval('public.deletion_registry_seq'),'property_key',:'org'::uuid,:'project'::uuid,'held_key');
COMMIT;
"#,
        )
        .expect("registry seed");
    let output = child.wait_with_output().expect("registry seed wait");
    assert!(
        output.status.success(),
        "registry seed failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

pub(super) fn seed_deleted_property_key(fixture: &Fixture) {
    let project = dto::parse_id("prj", &fixture.project).expect("project");
    let config = settings("postgres");
    let mut child = Command::new("psql")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .args([
            "-X",
            "-qAt",
            "-h",
            &config.host,
            "-p",
            &config.port.to_string(),
            "-U",
            &config.user,
            "-d",
            &config.database,
            "-v",
            "ON_ERROR_STOP=1",
            "-v",
            &format!("project={project}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("psql deleted-key client");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(
            br#"
BEGIN;
SET LOCAL ROLE cp_owner;
INSERT INTO public.property_key_registry
    (project_id,key,status,first_seen_on,last_seen_on,probable_identifier)
VALUES
    (:'project'::uuid,'gone','deleted','2026-11-01','2026-11-10',false);
COMMIT;
"#,
        )
        .expect("deleted key seed");
    let output = child.wait_with_output().expect("deleted key wait");
    assert!(
        output.status.success(),
        "deleted key seed failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Drive `status=excluded` through the real registry job (`cp_collector`), not a seed.
pub(super) async fn exclude_via_registry_job(fixture: &Fixture, key: &str) {
    let project = dto::parse_id("prj", &fixture.project).expect("project");
    let pool = postgres::lazy_pool(&settings("cp_collector"), "registry_http_test")
        .expect("cp_collector pool");
    let jobs = RegistryJobs::new(pool, ClickHouseClient::default());
    let day = NaiveDate::from_ymd_opt(2026, 11, 10).expect("day");
    let counts = jobs
        .apply_observed(
            &[ObservedPropertyKey {
                project_id: project,
                key: key.into(),
                events_7d: 10,
                max_daily_cardinality: EXCLUDED_CARDINALITY + 1,
                first_seen_on: day,
                last_seen_on: day,
                redacted_values_7d: 0,
            }],
            &[],
        )
        .await
        .expect("registry job exclude");
    assert_eq!(counts.property_keys_upserted, 1);
    let status = psql_scalar(
        &format!(
            "SELECT status FROM public.property_key_registry WHERE project_id='{project}' AND key='{key}'"
        ),
        "postgres",
    );
    assert_eq!(status, "excluded", "registry job must set excluded");
}

/// Seed exactly `LIVE_KEY_LIMIT` live property keys so the next new key is auto_denied.
pub(super) fn seed_live_property_keys_at_limit(fixture: &Fixture) {
    let project = dto::parse_id("prj", &fixture.project).expect("project");
    let config = settings("postgres");
    let mut child = Command::new("psql")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .args([
            "-X",
            "-qAt",
            "-h",
            &config.host,
            "-p",
            &config.port.to_string(),
            "-U",
            &config.user,
            "-d",
            &config.database,
            "-v",
            "ON_ERROR_STOP=1",
            "-v",
            &format!("project={project}"),
            "-v",
            &format!("limit={LIVE_KEY_LIMIT}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("psql live-key seed");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(
            br#"
BEGIN;
SET LOCAL ROLE cp_owner;
INSERT INTO public.property_key_registry
    (project_id,key,status,first_seen_on,last_seen_on,probable_identifier)
SELECT
    :'project'::uuid,
    'live_' || g::text,
    'allowed',
    '2026-11-01',
    '2026-11-10',
    false
FROM generate_series(1, :'limit'::int) AS g;
COMMIT;
"#,
        )
        .expect("live-key seed");
    let output = child.wait_with_output().expect("live-key wait");
    assert!(
        output.status.success(),
        "live-key seed failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

pub(super) async fn create_funnel(router: &axum::Router, fixture: &Fixture) -> String {
    let body = serde_json::json!({
        "name": "E4 funnel",
        "steps": [
            {"type": "pageview", "path": "/a"},
            {"type": "pageview", "path": "/b"}
        ],
        "window": "visit"
    });
    let request = Request::builder()
        .method(Method::POST)
        .uri(funnels_collection_path(&fixture.home_org, &fixture.project))
        .header("cookie", &fixture.admin.cookie)
        .header("origin", "http://127.0.0.1")
        .header("x-csrf-token", &fixture.admin.csrf)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).expect("body")))
        .expect("request");
    let response = router.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    let parsed: Value = serde_json::from_slice(&bytes).expect("JSON");
    assert_eq!(status, StatusCode::CREATED, "{parsed}");
    parsed["id"].as_str().expect("funnel id").to_owned()
}

pub(super) fn seed_raw_floor(fixture: &Fixture, floor: &str) {
    seed_floor(fixture, Floor::Raw, floor);
}

/// A retention floor of the fixture project.
#[derive(Clone, Copy)]
pub(super) enum Floor {
    Raw,
    Aggregates,
}

pub(super) fn seed_floor(fixture: &Fixture, which: Floor, floor: &str) {
    let update: &[u8] = match which {
        Floor::Raw => {
            b"BEGIN;\nUPDATE public.project SET raw_floor_date = :'floor'::date WHERE id = :'project'::uuid;\nCOMMIT;\n"
        }
        Floor::Aggregates => {
            b"BEGIN;\nUPDATE public.project SET agg_floor_date = :'floor'::date WHERE id = :'project'::uuid;\nCOMMIT;\n"
        }
    };
    let project = dto::parse_id("prj", &fixture.project).expect("project");
    let config = settings("postgres");
    let mut child = Command::new("psql")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .args([
            "-X",
            "-qAt",
            "-h",
            &config.host,
            "-p",
            &config.port.to_string(),
            "-U",
            &config.user,
            "-d",
            &config.database,
            "-v",
            "ON_ERROR_STOP=1",
            "-v",
            &format!("project={project}"),
            "-v",
            &format!("floor={floor}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("psql raw_floor");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(update)
        .expect("floor seed");
    let output = child.wait_with_output().expect("raw_floor wait");
    assert!(
        output.status.success(),
        "raw_floor seed failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

pub(super) fn seed_probable_identifier_key(fixture: &Fixture, key: &str) {
    let project = dto::parse_id("prj", &fixture.project).expect("project");
    let config = settings("postgres");
    let mut child = Command::new("psql")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .args([
            "-X",
            "-qAt",
            "-h",
            &config.host,
            "-p",
            &config.port.to_string(),
            "-U",
            &config.user,
            "-d",
            &config.database,
            "-v",
            "ON_ERROR_STOP=1",
            "-v",
            &format!("project={project}"),
            "-v",
            &format!("key={key}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("psql probable key");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(
            br#"
BEGIN;
INSERT INTO public.property_key_registry
    (project_id,key,status,first_seen_on,last_seen_on,probable_identifier)
VALUES
    (:'project'::uuid,:'key','allowed','2026-11-01','2026-11-10',true)
ON CONFLICT (project_id,key) DO UPDATE
SET probable_identifier = true, status = 'allowed';
COMMIT;
"#,
        )
        .expect("probable seed");
    let output = child.wait_with_output().expect("probable wait");
    assert!(
        output.status.success(),
        "probable seed failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

pub(super) fn seed_full_period_gap(fixture: &Fixture) {
    let project = dto::parse_id("prj", &fixture.project).expect("project");
    let config = settings("postgres");
    let mut child = Command::new("psql")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .args([
            "-X",
            "-qAt",
            "-h",
            &config.host,
            "-p",
            &config.port.to_string(),
            "-U",
            &config.user,
            "-d",
            &config.database,
            "-v",
            "ON_ERROR_STOP=1",
            "-v",
            &format!("project={project}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("psql gap");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(
            br#"
BEGIN;
INSERT INTO public.data_gaps (project_id, environment_id, from_ts, to_ts, reason)
SELECT :'project'::uuid, e.id, '2026-10-01T00:00:00Z', '2026-12-01T00:00:00Z',
       'restore_backup_older_than_replay'
FROM public.environment e
WHERE e.project_id = :'project'::uuid AND e.kind = 'production';
COMMIT;
"#,
        )
        .expect("gap seed");
    let output = child.wait_with_output().expect("gap wait");
    assert!(
        output.status.success(),
        "gap seed failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

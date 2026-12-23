//! Live HTTP coverage of `listPropertyKeys` (3-04 debt): the registry as the
//! registry job left it, `deleted` keys with their status, held keys hidden,
//! a project-wide list behind a validated `environment`, at most 400 keys.
use super::goals_http_tests::{Fixture, app, call, seed, settings};
use crate::{dto, http};
use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::Write,
    process::{Command, Stdio},
};
use uuid::Uuid;

/// DTO fixture of this operation; the live items must carry the same fields.
const DTO_FIXTURE: &str =
    include_str!("../../../../docs/contracts/fixtures/dto/property-keys.json");

fn properties_path(org: &str, project: &str, query: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/properties{query}")
}

fn psql(fixture: &Fixture, script: &[u8]) {
    let config = settings("postgres");
    let org = dto::parse_id("org", &fixture.home_org).expect("org TypeID");
    let project = dto::parse_id("prj", &fixture.project).expect("project TypeID");
    let other = dto::parse_id("prj", &fixture.project_b).expect("project TypeID");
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
            "-v",
            &format!("other={other}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("psql fixture client");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(script)
        .expect("seed input");
    let output = child.wait_with_output().expect("seed");
    assert!(
        output.status.success(),
        "registry seed failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The DTO case `property-keys-registry` plus a held key above everything,
/// and 450 keys of the other project. `property_key_hold` is the earliest open
/// hold of this project: a later hold, a voided earlier one and the other
/// project's earlier one do not move it.
fn seed_registry(fixture: &Fixture) {
    psql(
        fixture,
        br#"
BEGIN;
INSERT INTO public.property_key_registry
    (project_id,key,status,events_7d,max_daily_cardinality,probable_identifier,high_cardinality,redacted_values_7d,first_seen_on,last_seen_on)
VALUES
    (:'project','plan','allowed',18450,4,false,false,0,'2026-10-20','2026-11-10'),
    (:'project','session_hash','allowed',18450,8120,true,false,3,'2026-10-20','2026-11-10'),
    (:'project','utm_variant','excluded',9200,142000,true,true,0,'2026-10-20','2026-11-10'),
    (:'project','coupon','denied',311,57,false,false,0,'2026-10-20','2026-11-10'),
    (:'project','ab_bucket','auto_denied',44,2,false,false,0,'2026-11-09','2026-11-10'),
    (:'project','referral_code','pending_approval',7,7,false,false,0,'2026-11-10','2026-11-10'),
    (:'project','held_key','allowed',99999,3,false,false,0,'2026-10-20','2026-11-10');
INSERT INTO public.registry_hold (registry_seq,kind,organization_id,project_id,key_name,held_at,voided_at)
VALUES
    (nextval('public.deletion_registry_seq'),'property_key',:'org',:'project','held_key','2026-11-10T22:15:00Z',NULL),
    (nextval('public.deletion_registry_seq'),'property_key',:'org',:'project','unseen_key','2026-11-11T06:00:00Z',NULL),
    (nextval('public.deletion_registry_seq'),'property_key',:'org',:'project','voided_key','2026-11-01T00:00:00Z','2026-11-02T00:00:00Z'),
    (nextval('public.deletion_registry_seq'),'property_key',:'org',:'other','held_key','2026-11-01T00:00:00Z',NULL);
INSERT INTO public.property_key_registry
    (project_id,key,status,events_7d,max_daily_cardinality,first_seen_on,last_seen_on)
SELECT :'other'::uuid, 'k' || lpad(g::text,3,'0'), 'allowed', 1000 - g, 1, '2026-11-01', '2026-11-10'
FROM generate_series(0,449) AS g;
SET LOCAL ROLE cp_owner;
INSERT INTO public.property_key_registry
    (project_id,key,status,events_7d,max_daily_cardinality,first_seen_on,last_seen_on)
VALUES (:'project','customer_email','deleted',120,95,'2026-10-20','2026-11-02');
COMMIT;
"#,
    );
}

fn dto_case(id: &str) -> Value {
    let doc: Value = serde_json::from_str(DTO_FIXTURE).expect("DTO fixture JSON");
    doc["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|case| case["id"] == id)
        .unwrap_or_else(|| panic!("DTO case {id}"))["response"]
        .clone()
}

fn fields(item: &Value) -> BTreeSet<String> {
    item.as_object().expect("item").keys().cloned().collect()
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn property_keys_list_the_registry_without_held_keys() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    let org = &fixture.home_org;
    let project = &fixture.project;

    // Before the registry job saw a key: the empty DTO case.
    let (status, body) = call(
        &router,
        Method::GET,
        &properties_path(org, project, "?environment=staging"),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, dto_case("property-keys-empty"));

    seed_registry(&fixture);
    let expected = dto_case("property-keys-registry");
    for environment in ["production", "staging"] {
        let (status, body) = call(
            &router,
            Method::GET,
            &properties_path(org, project, &format!("?environment={environment}")),
            &fixture.admin,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{environment}: {body}");
        assert_eq!(
            body, expected,
            "{environment}: the registry is project-wide"
        );
    }
    let fixture_fields = fields(&expected["items"][0]);
    for item in expected["items"].as_array().expect("items") {
        assert_eq!(fields(item), fixture_fields);
    }

    // The other project: 450 live keys, the first 400 by events_7d.
    let (status, body) = call(
        &router,
        Method::GET,
        &properties_path(org, &fixture.project_b, "?environment=production"),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["over_project_limit"], json!(true));
    assert_eq!(
        body["property_key_hold"],
        json!({"held_at": "2026-11-01T00:00:00Z"}),
        "a hold of a key the project never sent still counts"
    );
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 400);
    assert_eq!(items[0]["key"], "k000");
    assert_eq!(items[399]["key"], "k399");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn property_keys_refuse_environment_foreign_org_and_missing_project() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);
    let org = &fixture.home_org;
    let project = &fixture.project;

    for (query, code) in [("", "required"), ("?environment=dev", "invalid_format")] {
        let (status, body) = call(
            &router,
            Method::GET,
            &properties_path(org, project, query),
            &fixture.admin,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}: {body}");
        assert_eq!(body["code"], "validation_failed");
        assert_eq!(
            body["details"]["fields"],
            json!([{"path": "query.environment", "code": code}])
        );
    }

    let (status, body) = call(
        &router,
        Method::GET,
        &properties_path(&fixture.foreign_org, project, "?environment=production"),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "not_member");

    let missing = dto::typeid("prj", Uuid::new_v4());
    let (status, body) = call(
        &router,
        Method::GET,
        &properties_path(org, &missing, "?environment=production"),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");
}

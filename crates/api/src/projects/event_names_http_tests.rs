//! E5 HTTP coverage for 3-05 S5 `listEventNames` (ADR-0006 п. 8): the editor
//! gets the top 1000 registry names, never a probable identifier or
//! `pageview`, and a goal or funnel still accepts a name typed by hand.
use super::goals_http_tests::{
    Fixture, app, call, funnel_path, funnels_path, goal_path, goals_path, seed, settings,
};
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
const DTO_FIXTURE: &str = include_str!("../../../../docs/contracts/fixtures/dto/event-names.json");

fn event_names_path(org: &str, project: &str) -> String {
    format!("/api/v1/orgs/{org}/projects/{project}/event-names")
}

fn project_uuid(typeid: &str) -> Uuid {
    dto::parse_id("prj", typeid).expect("project TypeID")
}

/// Registry rows as the registry job would leave them (superuser fixture).
/// 1001 browser names with ties in pairs, one server name above them all,
/// a probable identifier and `pageview` above everything, and a busier name
/// of the other project.
fn seed_registry(fixture: &Fixture) {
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
            &format!("project={}", project_uuid(&fixture.project)),
            "-v",
            &format!("other={}", project_uuid(&fixture.project_b)),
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
        .write_all(
            br#"
BEGIN;
INSERT INTO public.event_name_registry
    (project_id,name,events_7d,source_class,first_seen_on,last_seen_on,probable_identifier)
SELECT :'project'::uuid, 'evt_' || lpad(g::text,4,'0'), 1000 - (g - 1) / 2,
       'public_browser', current_date - 6, current_date, false
FROM generate_series(1,1001) AS g;
INSERT INTO public.event_name_registry
    (project_id,name,events_7d,source_class,first_seen_on,last_seen_on,probable_identifier)
VALUES
    (:'project', 'srv_invoice', 1500, 'trusted_server', current_date, current_date, false),
    (:'project', 'user_8f3a2b9c', 99999, 'public_browser', current_date, current_date, true),
    (:'project', 'pageview', 100000, 'public_browser', current_date, current_date, false),
    (:'other', 'other_project_only', 1000000, 'public_browser', current_date, current_date, false);
COMMIT;
"#,
        )
        .expect("seed input");
    let output = child.wait_with_output().expect("seed");
    assert!(
        output.status.success(),
        "registry insert failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn names(items: &[Value]) -> Vec<&str> {
    items
        .iter()
        .map(|item| item["name"].as_str().expect("name"))
        .collect()
}

fn fixture_item_fields() -> BTreeSet<String> {
    let doc: Value = serde_json::from_str(DTO_FIXTURE).expect("DTO fixture JSON");
    let item = &doc["cases"][0]["response"]["items"][0];
    item.as_object()
        .expect("fixture item")
        .keys()
        .cloned()
        .collect()
}

fn assert_ranked(items: &[Value]) {
    for pair in items.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let (ea, eb) = (a["events_7d"].as_i64(), b["events_7d"].as_i64());
        assert!(ea >= eb, "events_7d must not grow: {a} then {b}");
        if ea == eb {
            assert!(
                a["name"].as_str() < b["name"].as_str(),
                "tie by name: {a} {b}"
            );
        }
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn event_names_offer_top_1000_without_probable_identifiers() {
    let app = app();
    let fixture = seed(&app);
    seed_registry(&fixture);
    let (router, _) = http::router(app);

    let (status, body) = call(
        &router,
        Method::GET,
        &event_names_path(&fixture.home_org, &fixture.project),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 1000, "top-1000 bound");
    assert_eq!(
        items[0],
        json!({"name":"srv_invoice","events_7d":1500,"source_class":"trusted_server"})
    );
    let listed = names(items);
    assert_eq!(&listed[1..4], ["evt_0001", "evt_0002", "evt_0003"]);
    assert_eq!(listed[999], "evt_0999");
    for absent in [
        "pageview",
        "user_8f3a2b9c",
        "other_project_only",
        "evt_1000",
        "evt_1001",
    ] {
        assert!(!listed.contains(&absent), "{absent} must not be offered");
    }
    assert_ranked(items);
    let fields = fixture_item_fields();
    for item in items {
        let keys: BTreeSet<String> = item.as_object().expect("item").keys().cloned().collect();
        assert_eq!(keys, fields, "live item fields = DTO fixture fields");
    }

    // The other project sees only its own registry.
    let (status, body) = call(
        &router,
        Method::GET,
        &event_names_path(&fixture.home_org, &fixture.project_b),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["items"],
        json!([{"name":"other_project_only","events_7d":1000000,"source_class":"public_browser"}])
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn goals_and_funnels_accept_names_outside_the_suggestions() {
    let app = app();
    let fixture = seed(&app);
    seed_registry(&fixture);
    let (router, _) = http::router(app);
    let org = &fixture.home_org;
    let project = &fixture.project;

    // Below the top 1000, and not in the registry at all.
    for name in ["evt_1001", "never_seen_yet"] {
        let (status, body) = call(
            &router,
            Method::POST,
            &goals_path(org, project),
            &fixture.admin,
            Some(json!({"name": name, "match": {"type": "event", "name": name}})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{name}: {body}");
        assert_eq!(body["match"]["name"], name);
    }
    let (status, body) = call(
        &router,
        Method::POST,
        &funnels_path(org, project),
        &fixture.admin,
        Some(json!({
            "name": "Manual steps",
            "steps": [
                {"type": "pageview", "path": "/start"},
                {"type": "event", "name": "never_seen_step"}
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["steps"][1]["name"], "never_seen_step");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn goal_and_funnel_patches_accept_names_outside_the_suggestions() {
    let app = app();
    let fixture = seed(&app);
    seed_registry(&fixture);
    let (router, _) = http::router(app);
    let org = &fixture.home_org;
    let project = &fixture.project;

    // updateGoal renames only (the condition is immutable): a goal on a name
    // the registry never saw stays editable and keeps its condition.
    let (status, body) = call(
        &router,
        Method::POST,
        &goals_path(org, project),
        &fixture.admin,
        Some(json!({"name": "Manual", "match": {"type": "event", "name": "never_seen_goal"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let goal = body["id"].as_str().expect("goal id").to_owned();
    let (status, body) = call(
        &router,
        Method::PATCH,
        &goal_path(org, project, &goal),
        &fixture.admin,
        Some(json!({"name": "Manual renamed"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], "Manual renamed");
    assert_eq!(body["match"]["name"], "never_seen_goal");

    // updateFunnel replaces steps with names below the top 1000 and unseen.
    let (status, body) = call(
        &router,
        Method::POST,
        &funnels_path(org, project),
        &fixture.admin,
        Some(json!({
            "name": "Patched steps",
            "steps": [
                {"type": "pageview", "path": "/start"},
                {"type": "pageview", "path": "/end"}
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let funnel = body["id"].as_str().expect("funnel id").to_owned();
    let (status, body) = call(
        &router,
        Method::PATCH,
        &funnel_path(org, project, &funnel),
        &fixture.admin,
        Some(json!({
            "steps": [
                {"type": "event", "name": "evt_1001"},
                {"type": "event", "name": "never_seen_patch_step"}
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["steps"][0]["name"], "evt_1001");
    assert_eq!(body["steps"][1]["name"], "never_seen_patch_step");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn event_names_foreign_org_is_not_member_and_missing_project_is_404() {
    let app = app();
    let fixture = seed(&app);
    let (router, _) = http::router(app);

    let (status, body) = call(
        &router,
        Method::GET,
        &event_names_path(&fixture.foreign_org, &fixture.project),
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
        &event_names_path(&fixture.home_org, &missing),
        &fixture.admin,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");
}

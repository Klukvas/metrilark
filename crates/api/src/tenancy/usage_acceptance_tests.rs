//! Acceptance of the 3-11 card (S3) on mirror rows written the way
//! ingestion writes them, by `quota_state_upsert` as `cp_ingest`:
//! (1) a reseed with a new `seeded_epoch` replaces the mirror rows, negative
//! ones included, and the screen follows them; the signed sums the test
//! writes stay nested (`trusted_billable ⊆ billable ⊆ accepted`), which
//! only the writer can guarantee, so this checks the rows, not the API;
//! (2) the response total is the sum of the clamped `by_project` rows;
//! and `by_project` stays within 200 rows (100 live + 100 created and
//! deleted in the window, ADR-0004 п. 5 / m-32).
use super::usage_fixture::{
    app, assert_invariant_logged, get_usage, get_usage_logged, member, organization, psql,
};
use crate::http;
use axum::http::StatusCode;
use metrilark_metering::usage_screen::{BY_PROJECT_LIMIT, MirrorCounts, SignedTotals};
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

const COUNTERS: [&str; 6] = [
    "accepted",
    "billable",
    "trusted_billable",
    "bot",
    "staging",
    "diagnostic",
];

/// A live trial of `owner`, readable by `viewer`, with `projects` projects.
fn trial_organization(
    owner: &super::usage_fixture::Member,
    viewer: &super::usage_fixture::Member,
    projects: u32,
) -> (Uuid, HashMap<String, String>) {
    let org = organization(owner, Some(viewer));
    let rows = psql(
        "postgres",
        &[("org", org.to_string()), ("projects", projects.to_string())],
        r#"
BEGIN;
UPDATE public.organization SET trial_eligible=true,trial_started_at=date_trunc('hour',now())-interval '1 day' WHERE id=:'org';
INSERT INTO public.project (organization_id,name,timezone)
SELECT :'org','Usage acceptance ' || lpad(n::text,3,'0'),'Etc/UTC' FROM generate_series(1,:projects) n;
COMMIT;
SELECT 'start|' || trial_started_at FROM public.organization WHERE id=:'org';
SELECT 'p' || lpad(row_number() OVER (ORDER BY name)::text,3,'0') || '|' || id FROM public.project WHERE organization_id=:'org';
"#,
    );
    (org, rows)
}

/// One mirror batch for the trial window under `epoch`, as ingestion's
/// leader sends it. Every state is accepted: nothing is skipped.
fn mirror(org: Uuid, start: &str, epoch: u32, projects: &[(Uuid, [i64; 6])]) {
    let rows: Vec<String> = projects
        .iter()
        .map(|(id, c)| {
            format!(
                "ROW('{org}','{start}','{id}',{},{},{},{},{},{})::public.quota_state_project_input",
                c[0], c[1], c[2], c[3], c[4], c[5]
            )
        })
        .collect();
    let script = format!(
        "SELECT 'skipped|' || public.quota_state_upsert('usage-acceptance',\
         ARRAY[ROW('{org}','{start}',ARRAY[]::text[],{epoch})::public.quota_state_input],\
         ARRAY[{}]::public.quota_state_project_input[]);",
        rows.join(",")
    );
    let result = psql("cp_ingest", &[], &script);
    assert_eq!(
        result["skipped"], "0",
        "the trial window is the organization's"
    );
}

/// The signed mirror rows of the window, read back as stored.
fn stored_rows(org: Uuid) -> Vec<MirrorCounts> {
    let rows = psql(
        "postgres",
        &[("org", org.to_string())],
        "SELECT 'r' || q.project_id || '|' || concat_ws(',',prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic)
         FROM public.quota_state_project q JOIN public.organization o ON o.id=q.organization_id
         WHERE q.organization_id=:'org' AND q.window_start=o.trial_started_at;",
    );
    rows.values()
        .map(|line| {
            let c: Vec<i64> = line
                .split(',')
                .map(|v| v.parse().expect("bigint"))
                .collect();
            MirrorCounts {
                prod_accepted: c[0],
                prod_billable: c[1],
                trusted_billable: c[2],
                bot: c[3],
                staging: c[4],
                diagnostic: c[5],
            }
        })
        .collect()
}

/// Level (2): every response counter is the sum of the clamped rows.
fn assert_total_of_rows(body: &Value) {
    let rows = body["by_project"].as_array().expect("by_project");
    for counter in COUNTERS {
        let sum: i64 = rows
            .iter()
            .map(|row| {
                let value = row["counts"][counter].as_i64().expect("counter");
                assert!(value >= 0, "{counter} is clamped: {row}");
                value
            })
            .sum();
        assert_eq!(body["counts"][counter], sum, "{counter}: {body}");
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn usage_follows_a_reseed_that_replaces_mirror_rows() {
    let app = app();
    let owner = member(&app, "owner");
    let viewer = member(&app, "viewer");
    let (org, rows) = trial_organization(&owner, &viewer, 2);
    let start = rows["start"].clone();
    let (a, b) = (
        Uuid::parse_str(&rows["p001"]).expect("a"),
        Uuid::parse_str(&rows["p002"]).expect("b"),
    );
    let (router, _) = http::router(app);

    mirror(
        org,
        &start,
        1,
        &[(a, [100, 80, 30, 20, 5, 1]), (b, [50, 40, 10, 10, 0, 0])],
    );
    assert!(SignedTotals::of(stored_rows(org)).nested(), "level (1)");
    let (status, body) = get_usage(&router, &viewer, org).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_total_of_rows(&body);
    assert_eq!(
        body["counts"],
        json!({"accepted":150,"billable":120,"trusted_billable":40,"bot":30,"staging":5,"diagnostic":1})
    );

    // A reseed (new epoch) may leave a project below zero: the hours it
    // lost belong to the other one. Signed sums stay nested.
    mirror(
        org,
        &start,
        2,
        &[(a, [-10, -12, -15, 2, -3, 0]), (b, [30, 25, 20, 5, 0, 0])],
    );
    let signed = SignedTotals::of(stored_rows(org));
    assert!(signed.nested(), "level (1) after the reseed: {signed:?}");
    assert_eq!((signed.accepted, signed.billable), (20, 13));
    let (status, body) = get_usage(&router, &viewer, org).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_total_of_rows(&body);
    assert_eq!(
        body["counts"],
        json!({"accepted":30,"billable":25,"trusted_billable":20,"bot":7,"staging":0,"diagnostic":0}),
        "the clamped total is not the signed one: ⊆ is promised on signed sums only"
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn usage_by_project_stays_within_two_hundred_rows() {
    let app = app();
    let owner = member(&app, "owner");
    let viewer = member(&app, "viewer");
    let total = u32::try_from(BY_PROJECT_LIMIT).expect("limit");
    let (org, rows) = trial_organization(&owner, &viewer, total);
    let start = rows["start"].clone();
    let projects: Vec<(Uuid, [i64; 6])> = (1..=total)
        .map(|n| {
            let id = Uuid::parse_str(&rows[&format!("p{n:03}")]).expect("project");
            (id, [i64::from(n), i64::from(n), 0, 0, 1, 0])
        })
        .collect();
    mirror(org, &start, 1, &projects);
    // Half of them were created and deleted inside the window: tombstones
    // keep their rows until the window ends.
    psql(
        "postgres",
        &[("org", org.to_string())],
        "UPDATE public.project SET lifecycle_state='deleted',name=NULL
         WHERE organization_id=:'org' AND name>'Usage acceptance 100';",
    );
    let (router, _) = http::router(app);
    let (status, body) = get_usage(&router, &viewer, org).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = body["by_project"].as_array().expect("by_project");
    assert_eq!(listed.len(), BY_PROJECT_LIMIT);
    assert_eq!(
        listed
            .iter()
            .filter(|row| row["deleted"] == true && row["name"].is_null())
            .count(),
        100
    );
    let ids: Vec<&str> = listed
        .iter()
        .map(|row| row["project_id"].as_str().expect("id"))
        .collect();
    let mut sorted = projects.iter().map(|(id, _)| *id).collect::<Vec<_>>();
    sorted.sort();
    let expected: Vec<String> = sorted
        .into_iter()
        .map(|id| crate::dto::typeid("prj", id))
        .collect();
    assert_eq!(ids, expected, "ordered by project_id");
    assert_total_of_rows(&body);
    assert_eq!(
        body["counts"]["accepted"],
        i64::from(total * (total + 1) / 2)
    );

    // A 201st row breaks the bound the schema promises: no partial screen.
    psql(
        "postgres",
        &[("org", org.to_string())],
        r#"
INSERT INTO public.project (organization_id,name,timezone) VALUES (:'org','Usage acceptance extra','Etc/UTC') RETURNING id AS extra \gset
INSERT INTO public.quota_state_project (organization_id,window_start,project_id,prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic)
SELECT :'org',trial_started_at,:'extra',1,1,0,0,0,0 FROM public.organization WHERE id=:'org';
"#,
    );
    let (status, body, events) = get_usage_logged(&router, &viewer, org).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["code"], "internal_error");
    assert_invariant_logged(&events);
}

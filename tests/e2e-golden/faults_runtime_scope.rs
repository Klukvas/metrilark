//! ADR-0006 «Проверка» п. 10 (3-07 S5): two projects with the same
//! `event_id` and the same `visitor_id`; every template with the other's
//! scope returns 0 rows.
//!
//! A case with one project and no timezone history gets a twin project in
//! the same organization (ids derived from the case's, goals and funnels
//! included). Before every report the twin receives a copy of the case's raw
//! rows and dirty days, with only `project_id` and `environment_id`
//! replaced, so `event_id`, `visitor_id`, `accepted_at` and every other
//! column stay equal, and the product day builder builds its days. Then:
//! the case's own report is compared with golden as always, while the twin's
//! rows exist (a template that leaked across projects would count them
//! twice), and the same report asked of the twin must answer exactly what
//! the case's project answered, ids replaced (one that leaked would count
//! both). At the end the twin's raw rows must be the case's, ids replaced.
use super::chain::{CaseRun, STREAM};
use super::control::{self, Organization};
use super::faults_runtime::RuntimeFault;
use super::report::{Outcome, Verdict, comparable, mismatch, same};
use super::warehouse::{self, RawRow};
use super::wire;
use crate::dto;
use serde_json::Value;
use sqlx::PgPool;
use sqlx::postgres::PgConnectOptions;
use uuid::Uuid;

/// Low bits flipped to derive a twin id: the UUID version and variant stay.
const TWIN_MASK: u128 = 0x7a11_5c0e;
const COPY_RAW: &str = include_str!("sql/twin_copy_raw.ch.sql");
const COPY_RAW_STAGING: &str = include_str!("sql/twin_copy_raw_staging.ch.sql");
const COPY_DIRTY_DAYS: &str = include_str!("sql/twin_copy_dirty_days.ch.sql");

/// The twin project of a case and how its ids map from the case's.
pub struct Twin {
    of: Uuid,
    project: Uuid,
    /// Environment ids of the case, and of the twin in the same order.
    from: Vec<Uuid>,
    to: Vec<Uuid>,
    api: wire::Api,
    /// Every id of the case as text (UUID and TypeID) → the twin's.
    replacements: Vec<(String, String)>,
    /// Reports the twin answered.
    pub reports: usize,
}

fn twin_id(id: Uuid) -> Uuid {
    Uuid::from_u128(id.as_u128() ^ TWIN_MASK)
}

/// Whether a case gets a twin: one project, no timezone history (a switch
/// would have to be replayed on the twin at the same instants).
pub fn eligible(case: &Value, fault: RuntimeFault) -> bool {
    let empty = |value: &Value| value.as_array().is_none_or(Vec::is_empty);
    fault != RuntimeFault::PowerLoss
        && empty(&case["additional_projects"])
        && empty(&case["project"]["timezone_history"])
}

fn replacements(project: &Value) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut add = |id: Uuid, prefix: Option<&str>| {
        let twin = twin_id(id);
        pairs.push((id.to_string(), twin.to_string()));
        if let Some(prefix) = prefix {
            pairs.push((dto::typeid(prefix, id), dto::typeid(prefix, twin)));
        }
    };
    add(
        control::uuid(&project["project_id"], "project_id"),
        Some("prj"),
    );
    for id in project["environments"]
        .as_object()
        .expect("environments")
        .values()
    {
        add(control::uuid(id, "environment id"), None);
    }
    for list in ["goals", "funnels"] {
        for item in project[list].as_array().into_iter().flatten() {
            let text = item["id"].as_str().expect("TypeID");
            let (prefix, _) = text.split_once('_').expect("TypeID prefix");
            let id = metrilark_ingestion::ids::parse_typeid(text, prefix)
                .unwrap_or_else(|error| panic!("{text}: {error:?}"));
            add(id, Some(prefix));
        }
    }
    pairs
}

/// `value` with every id of the case replaced by the twin's.
fn rewrite(value: &Value, replacements: &[(String, String)]) -> Value {
    let mut text = serde_json::to_string(value).expect("JSON");
    for (from, to) in replacements {
        text = text.replace(from.as_str(), to);
    }
    serde_json::from_str(&text).expect("rewritten JSON")
}

/// Seeds the twin of an eligible case.
pub async fn seed(
    admin: &PgPool,
    options: &PgConnectOptions,
    organization: &Organization,
    case: &Value,
    fault: RuntimeFault,
) -> Option<Twin> {
    if !eligible(case, fault) {
        return None;
    }
    let replacements = replacements(&case["project"]);
    let part = serde_json::json!({
        "project": rewrite(&case["project"], &replacements),
        "inputs": case["inputs"],
    });
    let tenant = control::seed_project(admin, options, organization, &part).await;
    let mut from = Vec::new();
    let mut to = Vec::new();
    for (key, id) in case["project"]["environments"]
        .as_object()
        .expect("environments")
    {
        from.push(control::uuid(id, "environment id"));
        to.push(tenant.environments[key].0);
    }
    let of = control::uuid(&case["project"]["project_id"], "project_id");
    Some(Twin {
        of,
        project: tenant.project,
        from,
        to,
        api: wire::Api::new(options, organization, tenant.project, STREAM),
        replacements,
        reports: 0,
    })
}

fn verdict(failures: Vec<String>) -> Verdict {
    if failures.is_empty() {
        Verdict::Passed
    } else {
        Verdict::Failed(failures.join("\n"))
    }
}

impl CaseRun<'_> {
    /// Copies the case's raw rows and dirty days to the twin, right after
    /// the worker wrote them and before the day builder runs: a day marker
    /// covers every raw row up to the run's source position, so rows copied
    /// after a build would be rows the marker claims (`catch_up`).
    pub(super) async fn copy_to_twin(&self) {
        let Some(twin) = &self.runtime.twin else {
            return;
        };
        let admin = warehouse::admin();
        let copies = [
            admin.query(COPY_RAW),
            admin.query(COPY_RAW_STAGING),
            admin.query(COPY_DIRTY_DAYS),
        ];
        for copy in copies {
            copy.param("twin", twin.project)
                .param("from", &twin.from)
                .param("to", &twin.to)
                .param("project", twin.of)
                .execute()
                .await
                .unwrap_or_else(|error| panic!("{}: copy to the twin: {error}", self.name));
        }
    }

    /// The report of the case asked of the twin: the answer of the case's
    /// project, ids replaced.
    pub(super) async fn twin_report(
        &mut self,
        index: usize,
        request: &Value,
        own: &(u16, Value),
    ) -> Option<Outcome> {
        let twin = self.runtime.twin.as_mut()?;
        let answer = twin
            .api
            .request(&rewrite(request, &twin.replacements))
            .await;
        twin.reports += 1;
        let expected = rewrite(&comparable(own.0, &own.1), &twin.replacements);
        let actual = comparable(answer.0, &answer.1);
        let verdict = if answer.0 != own.0 {
            Verdict::Failed(format!("status {} for {}", answer.0, own.0))
        } else if same(&expected, &actual) {
            Verdict::Passed
        } else {
            Verdict::Failed(mismatch(&expected, &actual))
        };
        Some(Outcome::new(
            &self.name,
            format!("report#{index} of a twin project with the same event_id and visitor_id"),
            verdict,
        ))
    }

    /// At the end of a case: the twin holds the case's raw rows with only
    /// the ids replaced, and answered every report.
    pub(super) async fn twin_rows(&self) -> Option<Outcome> {
        let twin = self.runtime.twin.as_ref()?;
        let own = warehouse::raw_rows(twin.of).await;
        let expected: Vec<RawRow> = own
            .iter()
            .map(|row| {
                let index = twin
                    .from
                    .iter()
                    .position(|id| *id == row.environment_id)
                    .expect("environment of the case");
                RawRow {
                    environment_id: twin.to[index],
                    ..row.clone()
                }
            })
            .collect();
        let mut actual = warehouse::raw_rows(twin.project).await;
        // Environment ids differ between the two: compare in one order.
        let order = |row: &RawRow| {
            (
                twin.to.iter().position(|id| *id == row.environment_id),
                row.event_id.clone(),
                row.accepted_micros,
                row.source_class.clone(),
            )
        };
        let mut expected = expected;
        expected.sort_by_key(order);
        actual.sort_by_key(order);
        // Every golden operation is mounted (3-10 S7), so a case with
        // reports asks them all.
        let requested = self.case["expected"]["reports"]
            .as_array()
            .is_some_and(|reports| !reports.is_empty());
        let mut failures = Vec::new();
        if own.is_empty() {
            failures.push("the case has no raw rows to share with its twin".to_owned());
        }
        if requested && twin.reports == 0 {
            failures.push("the twin answered no report".to_owned());
        }
        if actual != expected {
            failures.push(format!(
                "twin raw rows differ: {} rows for {} expected",
                actual.len(),
                expected.len()
            ));
        }
        Some(Outcome::new(
            &self.name,
            format!(
                "twin project: {} raw rows with the case's event_id and visitor_id, {} reports equal",
                actual.len(),
                twin.reports
            ),
            verdict(failures),
        ))
    }
}

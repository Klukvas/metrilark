//! Checks of the harness itself that need no fixture (run by `run.py` before
//! the chain, and by `cargo test` with `test-hooks`).
use super::case::{self, Step};
use super::compat;
use super::estimate;
use super::faults_runtime;
use super::faults_runtime_version;
use super::replay;
use super::report::{self, Verdict};
use super::usage;
use std::collections::BTreeSet;

/// Operations the chain requests (wire.rs).
const MOUNTED: [&str; 8] = [
    "getOverviewReport",
    "getRangeEstimate",
    "getBreakdownReport",
    "getFunnelReport",
    "getGoalsReport",
    "getTimeseriesReport",
    "getRealtimeReport",
    "getPortfolioReport",
];

fn cases() -> Vec<(String, serde_json::Value)> {
    case::golden_files()
        .iter()
        .map(|path| (case::case_name(path), case::load(path)))
        .filter(|(_, value)| value.get("kind").and_then(|kind| kind.as_str()) != Some("replay"))
        .collect()
}

/// The `filter` values of a golden query as the server reads them: sent as
/// `wire.rs` sends them (one `filter=` pair each, form-encoded), decoded as
/// the API decodes its query string.
fn filters_on_the_wire(query: &serde_json::Value) -> Vec<String> {
    let mut sent = url::form_urlencoded::Serializer::new(String::new());
    for value in query["filter"].as_array().into_iter().flatten() {
        sent.append_pair("filter", value.as_str().expect("filter expression"));
    }
    url::form_urlencoded::parse(sent.finish().as_bytes())
        .map(|(_, value)| value.into_owned())
        .collect()
}

/// Every filtered golden report that is answered echoes in `data.filters`
/// the canonical groups the server makes of its query (metrics.md
/// «Фильтры»): a new filter case, encoding or grouping rule fails here
/// before the chain runs.
#[test]
fn every_filter_echo_is_the_servers() {
    let mut checked = 0;
    for (name, value) in cases() {
        for (index, report) in value["expected"]["reports"]
            .as_array()
            .expect("reports")
            .iter()
            .enumerate()
        {
            let expressions = filters_on_the_wire(&report["request"]["query"]);
            // `status` is written only for a refusal (README «reports[]»).
            let answered = report["status"].as_u64().unwrap_or(200) == 200;
            if expressions.is_empty() || !answered {
                continue;
            }
            let parsed = metrilark_query::ReportFilter::parse(&expressions)
                .unwrap_or_else(|invalid| panic!("{name}#{index}: {invalid:?}"));
            assert_eq!(
                parsed.to_json(),
                report["response"]["data"]["filters"],
                "{name}#{index}"
            );
            checked += 1;
        }
    }
    assert!(checked > 0, "no filtered golden report");
}

/// п. 12 expects frozen days from a filtered overview exactly when the
/// server reads its filter from aggregates (3-10 S9-1): the harness rule
/// agrees with the server's route (`overview_route` keeps the KPI days off
/// raw) and `ReportFilter::aggregate_form` on every filtered golden
/// overview without a goal, a `timezone` of its own or not.
#[test]
fn version_harness_reads_aggregates_where_the_server_does() {
    let mut checked = 0;
    let mut explicit_timezone = BTreeSet::new();
    for (name, value) in cases() {
        let project_timezone = value["project"]["timezone"].as_str().expect("timezone");
        for (index, report) in value["expected"]["reports"]
            .as_array()
            .expect("reports")
            .iter()
            .enumerate()
        {
            let request = &report["request"];
            let overview = request["operation"] == "getOverviewReport"
                && request["query"].get("goal_id").is_none();
            if filters_on_the_wire(&request["query"]).is_empty() || !overview {
                continue;
            }
            // No golden filtered overview asks a timezone of its own: each is
            // also asked in its project's zone and in a foreign one.
            for (label, request) in with_timezones(request, project_timezone) {
                let query = &request["query"];
                let expressions = filters_on_the_wire(query);
                let Some(server) = server_reads_aggregates(query, project_timezone, &expressions)
                else {
                    continue;
                };
                assert_eq!(
                    faults_runtime_version::reads_aggregates_filtered(&request, project_timezone),
                    server,
                    "{name}#{index} {label}"
                );
                checked += 1;
                if label != "as asked" {
                    explicit_timezone.insert((label, server));
                }
            }
        }
    }
    assert!(checked > 0, "no filtered golden overview");
    assert!(
        explicit_timezone.contains(&("in the project timezone", true))
            && explicit_timezone.contains(&("in a foreign timezone", false)),
        "{explicit_timezone:?}"
    );
}

/// The request as asked, with `timezone` set to the project's, and with a
/// foreign one.
fn with_timezones(
    request: &serde_json::Value,
    project_timezone: &str,
) -> Vec<(&'static str, serde_json::Value)> {
    let foreign = if project_timezone == "Asia/Tokyo" {
        "Europe/Kyiv"
    } else {
        "Asia/Tokyo"
    };
    let with = |timezone: &str| {
        let mut asked = request.clone();
        asked["query"]["timezone"] = timezone.into();
        asked
    };
    vec![
        ("as asked", request.clone()),
        ("in the project timezone", with(project_timezone)),
        ("in a foreign timezone", with(foreign)),
    ]
}

/// Whether the server reads the filtered overview's KPI from aggregates:
/// `None` for a request it refuses before routing.
fn server_reads_aggregates(
    query: &serde_json::Value,
    project_timezone: &str,
    expressions: &[String],
) -> Option<bool> {
    let filter = metrilark_query::ReportFilter::parse(expressions).ok()?;
    let report_timezone =
        metrilark_query::resolve_report_timezone(query["timezone"].as_str(), project_timezone)
            .ok()?;
    let day = |field: &str| query[field].as_str()?.parse().ok();
    let req = metrilark_query::ReportRequest {
        period: metrilark_query::Period {
            from: day("from")?,
            to: day("to")?,
        },
        report_timezone,
        report_tz: report_timezone.parse().ok()?,
        matches_project_timezone: metrilark_query::timezone_matches_project(
            report_timezone,
            project_timezone,
        ),
        compare: metrilark_query::CompareMode::None,
        now: chrono::Utc::now(),
    };
    let route = metrilark_query::overview_route(&req, expressions, false, false);
    Some(filter.aggregate_form().is_some() && !route.sources.force_raw)
}

/// Every golden report is requested through a mounted
/// operation of the chain: a fixture of an unmounted operation fails here
/// instead of waiting silently.
#[test]
fn every_golden_report_uses_a_mounted_operation() {
    let mounted: BTreeSet<&str> = crate::reports::REPORT_OPERATIONS
        .iter()
        .map(|operation| operation.name)
        .collect();
    for operation in MOUNTED {
        assert!(mounted.contains(operation), "{operation} is not mounted");
    }
    for (name, value) in cases() {
        for (index, report) in value["expected"]["reports"]
            .as_array()
            .expect("reports")
            .iter()
            .enumerate()
        {
            let operation = report["request"]["operation"].as_str().expect("operation");
            assert!(MOUNTED.contains(&operation), "{name}#{index}: {operation}");
        }
    }
}

#[test]
fn clocks_never_go_back_inside_a_case() {
    for (name, value) in cases() {
        let steps = case::timeline(&value);
        assert!(
            steps.windows(2).all(|pair| pair[0].0 <= pair[1].0),
            "{name}"
        );
        let inputs = steps
            .iter()
            .filter(|(_, step)| matches!(step, Step::Input { .. }))
            .count();
        let expected: usize = case::parts(&value)
            .iter()
            .map(|part| part["inputs"].as_array().expect("inputs").len())
            .sum();
        assert_eq!(inputs, expected, "{name}: every input is sent once");
    }
}

#[test]
fn equal_instants_send_inputs_before_reports() {
    for (name, value) in cases() {
        let steps = case::timeline(&value);
        for pair in steps.windows(2) {
            if pair[0].0 == pair[1].0 {
                assert!(
                    !matches!(
                        (&pair[0].1, &pair[1].1),
                        (Step::Report { .. }, Step::Input { .. })
                    ),
                    "{name}: a report at {} precedes an input of the same instant",
                    pair[0].0
                );
            }
        }
    }
}

#[test]
fn every_usage_month_is_read_once_after_its_last_input() {
    for (name, value) in cases() {
        let steps = case::timeline(&value);
        let closed: Vec<String> = (0..steps.len())
            .filter(|index| matches!(steps[*index].1, Step::Input { .. }))
            .filter(|index| case::closes_month(&steps, *index))
            .map(|index| usage::period(steps[index].0))
            .collect();
        let unique: BTreeSet<&String> = closed.iter().collect();
        assert_eq!(unique.len(), closed.len(), "{name}: a month closes twice");
        for part in case::parts(&value) {
            for row in part["expected"]["usage"].as_array().expect("usage") {
                let month = row["period_utc"].as_str().expect("period_utc").to_owned();
                assert!(closed.contains(&month), "{name}: {month} is never read");
            }
        }
    }
}

#[test]
fn usage_compares_every_count_of_every_row() {
    let expected = serde_json::json!([
        {"environment": "production", "period_utc": "2026-11", "accepted": 4, "billable": 3},
        {"environment": "staging", "period_utc": "2026-11", "accepted": 1, "billable": 0},
    ]);
    let row = |environment: &str, accepted, billable| {
        (
            (environment.to_owned(), "2026-11".to_owned()),
            (accepted, billable),
        )
    };
    let exact = usage::Usage::from([row("production", 4, 3), row("staging", 1, 0)]);
    let passed = |actual: &usage::Usage| {
        usage::compare("t", 0, "ledger", &expected, actual).verdict == Verdict::Passed
    };
    assert!(passed(&exact));
    for wrong in [
        usage::Usage::from([row("production", 4, 4), row("staging", 1, 0)]),
        usage::Usage::from([row("production", 4, 3)]),
        usage::Usage::from([row("production", 4, 3), row("staging", 1, 1)]),
    ] {
        assert!(!passed(&wrong), "{wrong:?}");
    }
}

#[test]
fn a_resend_turns_only_accepted_events_into_duplicates() {
    let first = serde_json::json!({"seq": 4, "http_status": 202, "results": [
        {"index": 0, "event_id": "a", "status": "accepted", "accepted_at": "2026-11-11T10:00:00Z"},
        {"index": 1, "event_id": "b", "status": "duplicate", "code": "business_key_duplicate",
         "accepted_at": "2026-11-11T09:00:00Z", "original_event_id": "c"},
        {"index": 2, "event_id": "d", "status": "rejected", "code": "too_late"},
    ]});
    let again = serde_json::json!({"seq": 4, "http_status": 202, "results": [
        {"index": 0, "event_id": "a", "status": "duplicate", "accepted_at": "2026-11-11T10:00:00Z"},
        {"index": 1, "event_id": "b", "status": "duplicate", "code": "business_key_duplicate",
         "accepted_at": "2026-11-11T09:00:00Z", "original_event_id": "c"},
        {"index": 2, "event_id": "d", "status": "rejected", "code": "too_late"},
    ]});
    assert_eq!(replay::resend_expectation(&first), again);
    let accepted_again = replay::compare_resend(
        "t",
        0,
        std::slice::from_ref(&first),
        std::slice::from_ref(&first),
    );
    assert_ne!(accepted_again.verdict, Verdict::Passed);
}

/// Review 3-07 S4 Major 1: raw membership is judged against the identities
/// ingestion accepted, so a lost or an extra raw row fails it.
#[test]
fn raw_membership_catches_a_lost_and_an_extra_row() {
    let environment = uuid::Uuid::from_u128(7);
    let project = serde_json::json!({"inputs": [
        {"seq": 1, "environment": "production", "source_class": "browser",
         "received_at": "2026-11-11T10:00:00Z"},
    ]});
    let answer = serde_json::json!({"results": [
        {"index": 0, "event_id": "a", "status": "accepted"},
        {"index": 1, "event_id": "b", "status": "accepted"},
        {"index": 2, "event_id": "c", "status": "rejected"},
    ]});
    let environments = std::collections::BTreeMap::from([("production".to_owned(), environment)]);
    let expected = report::accepted_identities(&project, &environments, &[answer]);
    let accepted_micros =
        case::instant(&project["inputs"][0]["received_at"], "received_at").timestamp_micros();
    let row = |event_id: &str, seq: i64| replay::Member {
        project_id: uuid::Uuid::from_u128(1),
        environment_id: environment,
        source_class: "browser".into(),
        event_id: event_id.into(),
        accepted_micros,
        journal_txid: 10,
        journal_seq: seq,
        ver: u64::try_from(i64::MAX - seq).expect("ver"),
    };
    let exact = [row("a", 1), row("b", 2)];
    assert_eq!(
        replay::membership_failures(&expected, &exact),
        Vec::<String>::new()
    );
    let lost = replay::membership_failures(&expected, &exact[..1]);
    assert!(
        lost.iter().any(|failure| failure.starts_with("missing")),
        "{lost:?}"
    );
    let extra = replay::membership_failures(&expected, &[row("a", 1), row("b", 2), row("c", 3)]);
    assert!(
        extra.iter().any(|failure| failure.starts_with("extra")),
        "{extra:?}"
    );
    let twice = replay::membership_failures(&expected, &[row("a", 1), row("b", 2), row("b", 4)]);
    assert!(
        twice.iter().any(|failure| failure.contains("rows for")),
        "{twice:?}"
    );
}

/// 3-07 S7, ADR-0006 «Проверка» п. 9: worker N maps every frozen journal
/// record of N−1 to the RowBinary bytes (or the error) worker N−1 did.
#[test]
fn frozen_journal_records_map_as_in_n_minus_1() {
    let failures = compat::frozen_failures();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// 3-07 S5: every ADR-0006 «Проверка» item left for a later runtime names
/// its reason and an owner ticket, and the runtime injections name their
/// golden cases.
#[test]
fn not_tested_rows_name_a_reason_and_an_owner() {
    let owner = |text: &str| {
        let bytes = text.as_bytes();
        bytes.len() == 4
            && bytes[0].is_ascii_digit()
            && bytes[1] == b'-'
            && text[2..].chars().all(|c| c.is_ascii_digit())
    };
    for (item, what, reason, ticket) in faults_runtime::NOT_TESTED {
        assert!(
            item.starts_with("п. ") && !what.is_empty() && !reason.is_empty(),
            "{item}: {what}"
        );
        assert!(owner(ticket), "{item}: owner {ticket:?}");
    }
    let names: BTreeSet<String> = cases().into_iter().map(|(name, _)| name).collect();
    let runtime = [
        faults_runtime::RESTART_CASE,
        faults_runtime::POWER_LOSS_CASE,
    ];
    for name in runtime
        .iter()
        .chain(faults_runtime_version::VERSION_CASES.iter())
    {
        assert!(names.contains(*name), "{name} is not a golden case");
    }
}

/// 3-07 S8: the range estimate of a golden report carries the report's
/// query and path, and is judged against the report's golden answer.
#[test]
fn a_range_estimate_agrees_with_its_report() {
    use serde_json::json;
    let breakdown = json!({
        "operation": "getBreakdownReport",
        "path": {"dimension": "path"},
        "query": {"environment": "production", "from": "2026-11-11", "to": "2026-11-11", "limit": 1},
        "now": "2026-11-12T00:00:31Z"
    });
    assert_eq!(
        estimate::request(&breakdown),
        Some(json!({"operation": "getRangeEstimate", "query": {
            "environment": "production", "from": "2026-11-11", "to": "2026-11-11",
            "limit": 1, "dimension": "path", "report": "breakdown"
        }}))
    );
    let portfolio = json!({"operation": "getPortfolioReport", "query": {}});
    assert_eq!(estimate::request(&portfolio), None);

    let allowed = json!({"request": breakdown, "response": {"data": []}});
    let verdict = |golden: &serde_json::Value, answer: (u16, serde_json::Value)| {
        estimate::compare("case", 0, golden, answer).verdict
    };
    let ok = json!({"report": "breakdown", "route": "raw", "allowed": true});
    assert_eq!(verdict(&allowed, (200, ok.clone())), Verdict::Passed);
    let wrong_route = json!({"report": "breakdown", "route": "cache", "allowed": true});
    assert!(matches!(
        verdict(&allowed, (200, wrong_route)),
        Verdict::Failed(_)
    ));
    let mut extra = ok.clone();
    extra["limit_reason"] = json!("raw_not_retained");
    assert!(matches!(
        verdict(&allowed, (200, extra)),
        Verdict::Failed(_)
    ));

    let limited = json!({"request": breakdown, "status": 422,
        "response": {"code": "raw_not_retained", "message": "…"}});
    let refused = json!({"report": "breakdown", "route": "raw", "allowed": false,
        "limit_reason": "raw_not_retained"});
    assert_eq!(verdict(&limited, (200, refused.clone())), Verdict::Passed);
    assert!(matches!(verdict(&limited, (200, ok)), Verdict::Failed(_)));
    let mut with_period = refused;
    with_period["allowed_period"] =
        json!({"from": "2026-11-20", "to": "2026-11-21", "max_days": 2});
    assert!(matches!(
        verdict(&limited, (200, with_period)),
        Verdict::Failed(_)
    ));

    let invalid = json!({"request": breakdown, "status": 422, "response": {
        "code": "validation_failed", "message": "…",
        "details": {"fields": [{"path": "query.from", "code": "period_in_future"}]}}});
    let same_refusal = json!({"code": "validation_failed", "message": "other text",
        "request_id": "req", "details": {"fields": [{"path": "query.from", "code": "period_in_future"}]}});
    assert_eq!(verdict(&invalid, (422, same_refusal)), Verdict::Passed);
    let other = json!({"report": "breakdown", "route": "raw", "allowed": true});
    assert!(matches!(
        verdict(&invalid, (200, other)),
        Verdict::Failed(_)
    ));
}

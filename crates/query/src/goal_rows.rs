//! `data` block of `getGoalsReport` from folded goal cells (3-05 S5).
//!
//! One place for what the HTTP handler and the golden harness both need:
//! every goal of the project folded over the period's days, its previous
//! side when the comparison has one, and the `comparison` echo.

use crate::compare::{CompareMode, PreviousPeriod};
use crate::comparison::comparison_echo;
use crate::goals::{
    GoalDimCell, GoalDimKey, GoalSide, VisitorsSide, assemble_goal_row, fold_goal_side,
};
use chrono::NaiveDate;
use serde_json::{Value, json};

/// A project goal as the report names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalSpec {
    pub goal_id: String,
    pub name: String,
    pub key: GoalDimKey,
}

/// Cells, days and denominator of one side (current or previous period).
#[derive(Debug, Clone, Copy)]
pub struct GoalsPeriodSide<'a> {
    pub cells: &'a [GoalDimCell],
    pub days: &'a [NaiveDate],
    /// The side's interval lies wholly inside data gaps.
    pub unavailable: bool,
    pub visitors: VisitorsSide,
}

impl GoalsPeriodSide<'_> {
    fn fold(&self, key: &GoalDimKey) -> GoalSide {
        fold_goal_side(self.cells, key, self.days, self.unavailable)
    }
}

/// What the comparison contributes to the goal rows.
#[derive(Debug, Clone)]
pub enum GoalsBaseline<'a> {
    /// `compare=none`, or the comparison block failed and went to `errors[]`.
    Absent,
    /// The previous period starts before `first_analytic_date`.
    Incomplete { comparison: Value },
    Previous {
        comparison: Value,
        side: GoalsPeriodSide<'a>,
    },
}

/// Which baseline the goal rows get.
///
/// `previous` is the comparison side (`comparison_side`); `comparison_failed`
/// — its block went to `errors[]` (`history_not_retained` /
/// `raw_not_retained`); `side` — the previous period's cells and
/// denominator, when they were loaded. An incomplete baseline needs no side.
pub fn goals_baseline<'a>(
    compare: CompareMode,
    previous: Option<&PreviousPeriod>,
    comparison_failed: bool,
    side: Option<GoalsPeriodSide<'a>>,
) -> GoalsBaseline<'a> {
    match (compare, previous) {
        (CompareMode::PreviousPeriod, Some(previous)) if !comparison_failed => {
            let comparison = comparison_echo(previous);
            match side {
                _ if previous.incomplete_baseline => GoalsBaseline::Incomplete { comparison },
                Some(side) => GoalsBaseline::Previous { comparison, side },
                None => GoalsBaseline::Absent,
            }
        }
        _ => GoalsBaseline::Absent,
    }
}

/// One goal's row: `goal_events` and `conversion_rate` over the current side,
/// with the previous side's values when the baseline has them.
fn goal_row(
    spec: &GoalSpec,
    current: GoalsPeriodSide<'_>,
    baseline: &GoalsBaseline<'_>,
    matches_project_timezone: bool,
) -> Value {
    let (previous, previous_visitors, compare, incomplete) = match baseline {
        GoalsBaseline::Absent => (None, None, CompareMode::None, false),
        GoalsBaseline::Incomplete { .. } => (None, None, CompareMode::PreviousPeriod, true),
        GoalsBaseline::Previous { side, .. } => (
            Some(side.fold(&spec.key)),
            Some(side.visitors),
            CompareMode::PreviousPeriod,
            false,
        ),
    };
    assemble_goal_row(
        &spec.goal_id,
        &spec.name,
        spec.key.source_class,
        spec.key.trusted_server,
        current.fold(&spec.key),
        previous,
        current.visitors,
        previous_visitors,
        compare,
        incomplete,
        matches_project_timezone,
    )
}

/// `{"goals": {"rows": [...]}}` plus `comparison` when there is a baseline.
pub fn assemble_goals_data(
    specs: &[GoalSpec],
    current: GoalsPeriodSide<'_>,
    baseline: &GoalsBaseline<'_>,
    matches_project_timezone: bool,
) -> Value {
    let rows: Vec<Value> = specs
        .iter()
        .map(|spec| goal_row(spec, current, baseline, matches_project_timezone))
        .collect();
    let mut data = json!({ "goals": { "rows": rows } });
    match baseline {
        GoalsBaseline::Absent => {}
        GoalsBaseline::Incomplete { comparison } | GoalsBaseline::Previous { comparison, .. } => {
            data["comparison"] = comparison.clone();
        }
    }
    data
}

/// Overview metrics with `goal_id`: the dictionary metrics followed by
/// `conversion_rate` and `goal_events` of that goal (metrics.md «Метрики»
/// order). The two are the goal's `getGoalsReport` row objects, so the
/// conversion has the same numerator, denominator and null reasons.
pub fn overview_metrics_with_goal(
    metrics: Vec<Value>,
    spec: &GoalSpec,
    current: GoalsPeriodSide<'_>,
    baseline: &GoalsBaseline<'_>,
    matches_project_timezone: bool,
) -> Vec<Value> {
    let row = goal_row(spec, current, baseline, matches_project_timezone);
    let by_key = |key: &str| {
        row["metrics"]
            .as_array()
            .and_then(|items| items.iter().find(|m| m["key"] == key))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let conversion = by_key("conversion_rate");
    let events = by_key("goal_events");
    metrics.into_iter().chain([conversion, events]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 11).expect("date")
    }

    fn spec() -> GoalSpec {
        GoalSpec {
            goal_id: "goal_x".into(),
            name: "Signup".into(),
            key: GoalDimKey {
                dimension: "name",
                value: "signup".into(),
                source_class: "public_browser",
                pageview: false,
                trusted_server: false,
            },
        }
    }

    fn cells() -> Vec<GoalDimCell> {
        vec![GoalDimCell {
            analytic_date: day(),
            source_class: "public_browser".into(),
            value: "signup".into(),
            events: 3,
            pageviews: 0,
            visitor_days: 1,
            pageview_visitor_days: 0,
        }]
    }

    #[test]
    fn absent_baseline_has_no_comparison_and_no_previous() {
        let cells = cells();
        let days = [day()];
        let data = assemble_goals_data(
            &[spec()],
            GoalsPeriodSide {
                cells: &cells,
                days: &days,
                unavailable: false,
                visitors: VisitorsSide {
                    visitors: 2,
                    unavailable: false,
                },
            },
            &GoalsBaseline::Absent,
            true,
        );
        assert!(data.get("comparison").is_none());
        let events = &data["goals"]["rows"][0]["metrics"][0];
        assert_eq!(events["value"], 3);
        assert!(events.get("previous").is_none());
    }

    #[test]
    fn incomplete_baseline_echoes_comparison_without_previous_values() {
        let cells = cells();
        let days = [day()];
        let comparison = json!({"from": "2026-11-10", "to": "2026-11-10"});
        let data = assemble_goals_data(
            &[spec()],
            GoalsPeriodSide {
                cells: &cells,
                days: &days,
                unavailable: false,
                visitors: VisitorsSide {
                    visitors: 2,
                    unavailable: false,
                },
            },
            &GoalsBaseline::Incomplete {
                comparison: comparison.clone(),
            },
            true,
        );
        assert_eq!(data["comparison"], comparison);
        let events = &data["goals"]["rows"][0]["metrics"][0];
        assert_eq!(events["change_reason"], "incomplete_baseline");
    }

    fn previous(incomplete_baseline: bool) -> PreviousPeriod {
        PreviousPeriod {
            period: crate::period::Period {
                from: NaiveDate::from_ymd_opt(2026, 11, 10).expect("date"),
                to: NaiveDate::from_ymd_opt(2026, 11, 10).expect("date"),
            },
            until: None,
            incomplete_baseline,
        }
    }

    #[test]
    fn baseline_follows_compare_mode_failure_and_loaded_side() {
        let cells = cells();
        let days = [day()];
        let side = GoalsPeriodSide {
            cells: &cells,
            days: &days,
            unavailable: false,
            visitors: VisitorsSide {
                visitors: 2,
                unavailable: false,
            },
        };
        let full = previous(false);
        assert!(matches!(
            goals_baseline(CompareMode::None, None, false, None),
            GoalsBaseline::Absent
        ));
        assert!(matches!(
            goals_baseline(CompareMode::PreviousPeriod, Some(&full), true, Some(side)),
            GoalsBaseline::Absent
        ));
        assert!(matches!(
            goals_baseline(CompareMode::PreviousPeriod, Some(&full), false, None),
            GoalsBaseline::Absent
        ));
        match goals_baseline(CompareMode::PreviousPeriod, Some(&full), false, Some(side)) {
            GoalsBaseline::Previous { comparison, side } => {
                assert_eq!(
                    comparison,
                    json!({"from": "2026-11-10", "to": "2026-11-10"})
                );
                assert_eq!(side.visitors.visitors, 2);
            }
            other => panic!("expected previous, got {other:?}"),
        }
        assert!(matches!(
            goals_baseline(
                CompareMode::PreviousPeriod,
                Some(&previous(true)),
                false,
                None
            ),
            GoalsBaseline::Incomplete { .. }
        ));
    }

    fn base_metrics() -> Vec<Value> {
        crate::overview::assemble_metrics(
            crate::overview::SideTotals {
                totals: metrilark_metrics::DayTotals {
                    visitors: 2,
                    ..Default::default()
                },
                unavailable: false,
            },
            None,
            CompareMode::None,
            false,
            true,
        )
    }

    fn keys(metrics: &[Value]) -> Vec<&str> {
        metrics.iter().filter_map(|m| m["key"].as_str()).collect()
    }

    #[test]
    fn overview_goal_metrics_append_conversion_then_goal_events() {
        let cells = cells();
        let days = [day()];
        let current = GoalsPeriodSide {
            cells: &cells,
            days: &days,
            unavailable: false,
            visitors: VisitorsSide {
                visitors: 2,
                unavailable: false,
            },
        };
        let base = base_metrics();
        let base_keys: Vec<String> = keys(&base).into_iter().map(str::to_owned).collect();
        let metrics =
            overview_metrics_with_goal(base, &spec(), current, &GoalsBaseline::Absent, true);
        let got = keys(&metrics);
        assert_eq!(got.len(), base_keys.len() + 2);
        assert_eq!(&got[..base_keys.len()], base_keys.as_slice());
        assert_eq!(&got[base_keys.len()..], ["conversion_rate", "goal_events"]);
        let conversion = &metrics[base_keys.len()];
        assert_eq!(conversion["value"], 0.5);
        assert_eq!(conversion["numerator"], 1);
        assert_eq!(conversion["denominator"], 2);
        assert_eq!(metrics[base_keys.len() + 1]["value"], 3);
    }

    #[test]
    fn overview_server_goal_has_no_conversion_only_goal_events() {
        let mut cells = cells();
        cells[0].source_class = "trusted_server".into();
        let days = [day()];
        let server = GoalSpec {
            key: GoalDimKey {
                source_class: "trusted_server",
                trusted_server: true,
                ..spec().key
            },
            ..spec()
        };
        let metrics = overview_metrics_with_goal(
            base_metrics(),
            &server,
            GoalsPeriodSide {
                cells: &cells,
                days: &days,
                unavailable: false,
                visitors: VisitorsSide {
                    visitors: 2,
                    unavailable: false,
                },
            },
            &GoalsBaseline::Absent,
            true,
        );
        let conversion = metrics
            .iter()
            .find(|m| m["key"] == "conversion_rate")
            .expect("conversion_rate");
        assert!(conversion["value"].is_null());
        assert_eq!(conversion["reason"], "no_visitor_identity");
        assert!(conversion.get("numerator").is_none());
        assert!(conversion.get("denominator").is_none());
        let events = metrics.last().expect("goal_events");
        assert_eq!(events["key"], "goal_events");
        assert_eq!(events["value"], 3);
    }
}

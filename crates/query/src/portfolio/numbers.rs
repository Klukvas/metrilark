//! Numbers of the portfolio: each project's sides from its day folds, its
//! metrics, and the totals from sums (metrics.md «Портфель»).

use super::{Baseline, ProjectPlan, SidePlan};
use crate::compare::CompareMode;
use crate::goal_rows::GoalSpec;
use crate::goals::{GoalDimCell, GoalSide, VisitorsSide, fold_goal_side, metric_conversion};
use crate::overview::{SideTotals, metric_json};
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metrics::{DayTotals, RawEvent, SourceCursor, build_day};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Counters of every project, in the order of `PortfolioProject.metrics`.
const COUNTERS: [&str; 4] = ["visitors", "pageviews", "events", "server_events"];

/// One read day of a project: its totals and the cells of its primary goal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DayFold {
    pub totals: DayTotals,
    pub goal_cells: Vec<GoalDimCell>,
}

/// F over the raw events of one analytic day, already cut by `accepted_at`
/// (the reads of today and of the paired «today»): totals and the cells of
/// the goal's dimension, as `agg_day` and `agg_dim_daily` hold them.
pub fn day_fold_of_events(
    events: &[RawEvent],
    goal: Option<&GoalSpec>,
    built_at: DateTime<Utc>,
) -> DayFold {
    let source = SourceCursor {
        epoch: 0,
        txid: 0,
        seq: 0,
    };
    let built = build_day(events, source, built_at);
    let goal_cells = goal.map_or_else(Vec::new, |spec| {
        built
            .agg_dim
            .iter()
            .filter(|row| row.dimension == spec.key.dimension)
            .filter(|row| spec.key.is_goal_cell(row.source_class.as_str(), &row.value))
            .map(|row| GoalDimCell {
                analytic_date: row.analytic_date,
                source_class: row.source_class.as_str().to_owned(),
                value: row.value.clone(),
                events: row.events,
                pageviews: row.pageviews,
                visitor_days: row.visitor_days,
                pageview_visitor_days: row.pageview_visitor_days,
            })
            .collect()
    });
    DayFold {
        totals: built
            .agg_day
            .as_ref()
            .map_or_else(DayTotals::default, DayTotals::from_agg_day),
        goal_cells,
    }
}

/// One raw day's primary-goal value as ClickHouse counts it
/// (`portfolio_raw_goal.ch.sql`, decision S7-11).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GoalValueCounts {
    /// Metric events with the value, any source: F's rank of the value.
    pub value_events: u64,
    /// Values F ranks ahead of it on that day.
    pub ranked_before: u64,
    pub browser_pageviews: u64,
    pub browser_events: u64,
    pub server_events: u64,
    /// Distinct visitors of browser metric events with the value.
    pub visitor_days: u64,
    /// Those of them with a browser pageview of the value.
    pub pageview_visitor_days: u64,
}

/// The fold of one raw day from counts made in ClickHouse, equal to
/// [`day_fold_of_events`] over the same rows: the four counters, and the
/// goal's cell when F keeps the value by name (fewer than the dimension's
/// cap ranked ahead of it; otherwise F folds it into `(other)` and the goal
/// counts nothing that day).
pub fn day_fold_of_counts(
    date: NaiveDate,
    totals: DayTotals,
    goal: Option<(&GoalSpec, GoalValueCounts)>,
) -> DayFold {
    let goal_cells = goal
        .filter(|(spec, counts)| {
            let cap = metrilark_metrics::dim_cap(spec.key.dimension);
            counts.value_events > 0 && counts.ranked_before < cap as u64
        })
        .map(|(spec, counts)| (!spec.key.trusted_server, spec, counts))
        // F has the goal's cell only when an event of its source has the
        // value: never a cell of zeros.
        .filter(|(browser, _, counts)| {
            if *browser {
                counts.browser_pageviews + counts.browser_events > 0
            } else {
                counts.server_events > 0
            }
        })
        .map(|(browser, spec, counts)| GoalDimCell {
            analytic_date: date,
            source_class: spec.key.source_class.to_owned(),
            value: spec.key.value.clone(),
            events: if browser {
                counts.browser_events
            } else {
                counts.server_events
            },
            pageviews: if browser { counts.browser_pageviews } else { 0 },
            visitor_days: if browser { counts.visitor_days } else { 0 },
            pageview_visitor_days: if browser {
                counts.pageview_visitor_days
            } else {
                0
            },
        })
        .into_iter()
        .collect();
    DayFold { totals, goal_cells }
}

/// One side of a project: the KPI totals and the goal's numerator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SideNumbers {
    pub totals: SideTotals,
    pub goal: GoalSide,
}

impl SideNumbers {
    fn unavailable() -> Self {
        Self {
            totals: SideTotals {
                totals: DayTotals::default(),
                unavailable: true,
            },
            goal: GoalSide {
                unavailable: true,
                ..GoalSide::default()
            },
        }
    }

    fn visitors(&self) -> VisitorsSide {
        VisitorsSide {
            visitors: self.totals.totals.visitors,
            unavailable: self.totals.unavailable,
        }
    }
}

/// Both sides of one project and what its metrics need besides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectNumbers {
    pub compare: CompareMode,
    pub current: SideNumbers,
    pub previous: Option<SideNumbers>,
    pub incomplete_baseline: bool,
    pub goal: Option<GoalSpec>,
}

fn fold_side(
    side: &SidePlan,
    folds: &BTreeMap<NaiveDate, DayFold>,
    goal: Option<&GoalSpec>,
) -> SideNumbers {
    if side.unavailable {
        return SideNumbers::unavailable();
    }
    let picked: Vec<&DayFold> = side
        .days
        .iter()
        .filter_map(|day| folds.get(&day.date))
        .collect();
    let totals = picked.iter().fold(DayTotals::default(), |sum, fold| {
        sum.saturating_add(fold.totals)
    });
    let cells: Vec<GoalDimCell> = picked
        .iter()
        .flat_map(|fold| fold.goal_cells.iter().cloned())
        .collect();
    let days: Vec<NaiveDate> = side.days.iter().map(|day| day.date).collect();
    SideNumbers {
        totals: SideTotals {
            totals,
            unavailable: false,
        },
        goal: goal.map_or_else(GoalSide::default, |spec| {
            fold_goal_side(&cells, &spec.key, &days, false)
        }),
    }
}

/// A project's sides from the folds of the days its plan reads (keyed by
/// analytic date: the two sides never share a day).
pub fn project_numbers(
    plan: &ProjectPlan,
    compare: CompareMode,
    folds: &BTreeMap<NaiveDate, DayFold>,
    goal: Option<GoalSpec>,
) -> ProjectNumbers {
    let previous = match &plan.baseline {
        Baseline::Absent | Baseline::Incomplete => None,
        Baseline::NotRetained => Some(SideNumbers::unavailable()),
        Baseline::Read(side) => Some(fold_side(side, folds, goal.as_ref())),
    };
    ProjectNumbers {
        compare,
        current: fold_side(&plan.current, folds, goal.as_ref()),
        previous,
        incomplete_baseline: plan.baseline == Baseline::Incomplete,
        goal,
    }
}

fn conversion(
    trusted_server: bool,
    current: &SideNumbers,
    previous: Option<&SideNumbers>,
    compare: CompareMode,
    incomplete_baseline: bool,
) -> Value {
    metric_conversion(
        trusted_server,
        current.goal,
        previous.map(|side| side.goal),
        current.visitors(),
        previous.map(SideNumbers::visitors),
        compare,
        incomplete_baseline,
        true,
    )
}

impl ProjectNumbers {
    /// `PortfolioProject.metrics`: the counters, then the primary goal's
    /// `conversion_rate` when the project has one.
    pub fn metrics(&self) -> Vec<Value> {
        let previous = self.previous.map(|side| side.totals);
        let mut metrics: Vec<Value> = COUNTERS
            .iter()
            .map(|key| {
                metric_json(
                    key,
                    self.current.totals,
                    previous,
                    self.compare,
                    self.incomplete_baseline,
                    true,
                )
            })
            .collect();
        if let Some(goal) = &self.goal {
            metrics.push(conversion(
                goal.key.trusted_server,
                &self.current,
                self.previous.as_ref(),
                self.compare,
                self.incomplete_baseline,
            ));
        }
        metrics
    }

    /// Whether the project's conversion enters the totals: it has a primary
    /// goal and a value, or a `no_denominator` 0/0 (never a server goal or
    /// a side in gaps).
    fn conversion_counts(&self, side: &SideNumbers) -> bool {
        self.goal
            .as_ref()
            .is_some_and(|goal| !goal.key.trusted_server)
            && !side.totals.unavailable
    }
}

/// Sum of the available sides; all of them null (or none) — null.
fn sum_sides<'a>(sides: impl Iterator<Item = &'a SideNumbers>) -> Option<SideNumbers> {
    sides
        .filter(|side| !side.totals.unavailable)
        .fold(None, |sum: Option<SideNumbers>, side| {
            let base = sum.unwrap_or(SideNumbers {
                totals: SideTotals::zero(),
                goal: GoalSide::default(),
            });
            Some(SideNumbers {
                totals: SideTotals {
                    totals: base.totals.totals.saturating_add(side.totals.totals),
                    unavailable: false,
                },
                goal: GoalSide {
                    goal_events: base.goal.goal_events.saturating_add(side.goal.goal_events),
                    converted_visitor_days: base
                        .goal
                        .converted_visitor_days
                        .saturating_add(side.goal.converted_visitor_days),
                    unavailable: false,
                },
            })
        })
}

/// One summed side over `projects`, keeping only what `counts` admits.
fn total_side(
    projects: &[ProjectNumbers],
    side: impl Fn(&ProjectNumbers) -> Option<&SideNumbers>,
    counts: impl Fn(&ProjectNumbers, &SideNumbers) -> bool,
) -> SideNumbers {
    let admitted = projects
        .iter()
        .filter_map(|project| side(project).filter(|s| counts(project, s)));
    sum_sides(admitted).unwrap_or_else(|| {
        if projects.is_empty() {
            SideNumbers {
                totals: SideTotals::zero(),
                goal: GoalSide::default(),
            }
        } else {
            SideNumbers::unavailable()
        }
    })
}

/// One project's comparison side is null (older than its aggregates or
/// wholly in gaps): the totals' `previous` would lack that project while
/// `current` has it, so its volume would read as growth (review m2,
/// decision S7-13). Like `incomplete_baseline`, the totals' `previous`
/// and `change` are null then.
fn a_baseline_is_unavailable(projects: &[ProjectNumbers]) -> bool {
    projects
        .iter()
        .filter_map(|p| p.previous.as_ref())
        .any(|side| side.totals.unavailable)
}

/// The totals' comparison side: null as a whole when any project's is.
fn total_previous(
    projects: &[ProjectNumbers],
    counts: impl Fn(&ProjectNumbers, &SideNumbers) -> bool,
    baseline_unavailable: bool,
) -> SideNumbers {
    if baseline_unavailable {
        return SideNumbers::unavailable();
    }
    total_side(projects, |p| p.previous.as_ref(), counts)
}

/// `PortfolioReport.totals.metrics`: counters summed over the projects
/// with a value; visitors as `project_daily_unique_sum`; `conversion_rate`
/// Σ numerators / Σ denominators of the projects with a primary goal, absent
/// when none has one. One `incomplete_baseline` makes every `previous` and
/// `change` of the totals null with that reason; one project's null
/// comparison side makes them null with `data_unavailable`.
pub fn totals(projects: &[ProjectNumbers], compare: CompareMode) -> Vec<Value> {
    let incomplete = projects.iter().any(|p| p.incomplete_baseline);
    let baseline_unavailable = a_baseline_is_unavailable(projects);
    let all = |_: &ProjectNumbers, _: &SideNumbers| true;
    let current = total_side(projects, |p| Some(&p.current), all);
    let previous = total_previous(projects, all, baseline_unavailable);
    let mut metrics: Vec<Value> = COUNTERS
        .iter()
        .map(|key| {
            let mut metric = metric_json(
                key,
                current.totals,
                Some(previous.totals),
                compare,
                incomplete,
                true,
            );
            if *key == "visitors" {
                metric["basis"] = json!("project_daily_unique_sum");
            }
            metric
        })
        .collect();
    let with_goal: Vec<ProjectNumbers> = projects
        .iter()
        .filter(|p| p.goal.is_some())
        .cloned()
        .collect();
    if !with_goal.is_empty() {
        let counts = |p: &ProjectNumbers, s: &SideNumbers| p.conversion_counts(s);
        let current = total_side(&with_goal, |p| Some(&p.current), counts);
        let previous = total_previous(&with_goal, counts, baseline_unavailable);
        metrics.push(conversion(
            false,
            &current,
            Some(&previous),
            compare,
            incomplete,
        ));
    }
    metrics
}

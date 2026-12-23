//! Day routing between aggregates and raw (ADR-0006 §6–7).

use crate::period::Period;
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use std::collections::BTreeMap;

pub use metrilark_metrics::{CURRENT_METRICS_V, SourceCursor};

/// Marker already present in `agg_day` for a project-day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AggDayMarker {
    pub metrics_v: u16,
    pub source: SourceCursor,
    /// Sum of event counters used for the raw-row budget estimate.
    pub events: u64,
}

/// Where a single analytic day is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaySource {
    /// Ready aggregate marker; numbers come from agg tables.
    Aggregates { metrics_v: u16 },
    /// Live or dirty day — `events_raw FINAL` (same F as builder, S3).
    Raw,
    /// Frozen day with no aggregate: empty, not a false zero from raw.
    Empty,
}

/// One day of a report plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayPlan {
    pub date: NaiveDate,
    pub source: DaySource,
}

/// Full routing result for a period.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeriodPlan {
    pub days: Vec<DayPlan>,
    /// Days read from frozen aggregates built under an older `metrics_v`.
    pub legacy_metrics_v_days: Vec<NaiveDate>,
}

impl PeriodPlan {
    pub fn needs_raw(&self) -> bool {
        self.days.iter().any(|d| matches!(d.source, DaySource::Raw))
    }

    pub fn raw_days(&self) -> impl Iterator<Item = NaiveDate> + '_ {
        self.days.iter().filter_map(|d| match d.source {
            DaySource::Raw => Some(d.date),
            _ => None,
        })
    }
}

/// Facts needed to route one day (from CH lookups).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DayFacts {
    pub marker: Option<AggDayMarker>,
    pub max_dirty: Option<SourceCursor>,
}

/// Route a single day (ADR-0006 §6 «Маршрутизация дня»).
pub fn route_day(date: NaiveDate, raw_floor: Option<NaiveDate>, facts: DayFacts) -> DaySource {
    let frozen = raw_floor.is_some_and(|floor| date < floor);
    if frozen {
        return match facts.marker {
            Some(m) => DaySource::Aggregates {
                metrics_v: m.metrics_v,
            },
            None => DaySource::Empty,
        };
    }
    match facts.marker {
        Some(m)
            if m.metrics_v == CURRENT_METRICS_V
                && facts.max_dirty.is_none_or(|dirty| m.source >= dirty) =>
        {
            DaySource::Aggregates {
                metrics_v: m.metrics_v,
            }
        }
        _ => DaySource::Raw,
    }
}

/// Build the day plan for an inclusive period.
pub fn plan_period(
    period: Period,
    raw_floor: Option<NaiveDate>,
    facts: &BTreeMap<NaiveDate, DayFacts>,
) -> PeriodPlan {
    let mut days = Vec::with_capacity(period.day_count() as usize);
    let mut legacy = Vec::new();
    let mut cursor = period.from;
    loop {
        let day_facts = facts.get(&cursor).copied().unwrap_or_default();
        let source = route_day(cursor, raw_floor, day_facts);
        if let DaySource::Aggregates { metrics_v } = source
            && metrics_v != CURRENT_METRICS_V
        {
            legacy.push(cursor);
        }
        days.push(DayPlan {
            date: cursor,
            source,
        });
        if cursor == period.to {
            break;
        }
        cursor = cursor
            .succ_opt()
            .expect("period dates are valid calendar days");
    }
    PeriodPlan {
        days,
        legacy_metrics_v_days: legacy,
    }
}

/// Sum of `events` on markers for days that the plan reads from raw.
/// Used to estimate the raw row budget (ADR-0006 §7).
pub fn estimated_raw_rows(plan: &PeriodPlan, facts: &BTreeMap<NaiveDate, DayFacts>) -> u64 {
    plan.raw_days()
        .map(|day| {
            facts
                .get(&day)
                .and_then(|f| f.marker)
                .map(|m| m.events)
                .unwrap_or(0)
        })
        .sum()
}

/// Sum of `events` on markers for every day of the plan, whatever its source.
///
/// A funnel reads `events_raw` for each non-empty day, including days that
/// already have aggregates, so its budget (ADR-0006 §7: «сумма событий дней
/// периода») cannot use [`estimated_raw_rows`], which counts raw-routed days only.
/// Empty days carry no marker and add 0.
pub fn estimated_all_days_raw_rows(
    plan: &PeriodPlan,
    facts: &BTreeMap<NaiveDate, DayFacts>,
) -> u64 {
    plan.days
        .iter()
        .filter_map(|day| facts.get(&day.date).and_then(|f| f.marker))
        .map(|marker| marker.events)
        .fold(0u64, u64::saturating_add)
}

/// Matching-TZ partial day: which analytic date is cut, and the exclusive bound.
///
/// Analytic dates and `until`/`now` are interpreted in `report_tz` (project TZ when
/// matching). Shared by overview fold, goals cells, and visitors denominator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchingDayCut {
    pub partial: bool,
    /// Exclusive upper bound (`accepted_at` / bucket_utc < cut) on a partial day.
    pub cut: Option<DateTime<Utc>>,
}

/// Whether `until`/`today` make this day partial, and the cut to apply, by
/// local dates of `report_tz`. Reports in the project timezone take it from
/// the timezone history instead (`DayBounds::day_cut`).
pub fn matching_day_cut(
    day: NaiveDate,
    until: Option<DateTime<Utc>>,
    report_tz: Tz,
    now: DateTime<Utc>,
) -> MatchingDayCut {
    let until_cuts = until.is_some_and(|u| u.with_timezone(&report_tz).date_naive() == day);
    let is_today = now.with_timezone(&report_tz).date_naive() == day;
    let partial = until_cuts || (until.is_none() && is_today);
    let cut = until
        .filter(|_| until_cuts)
        .or_else(|| (until.is_none() && is_today).then_some(now));
    MatchingDayCut { partial, cut }
}

/// Effective read source for one plan day (overview vs breakdown/goals).
///
/// `force_raw`: form filters require past raw — every non-empty day reads F.
/// `partial_aggregates_need_raw`: breakdown/goals have no dim-15m, so a partial
/// aggregate day re-reads raw; overview uses `agg_15m` instead (`false`).
pub fn matching_day_source(
    source: DaySource,
    partial: bool,
    force_raw: bool,
    partial_aggregates_need_raw: bool,
) -> DaySource {
    match source {
        DaySource::Empty => DaySource::Empty,
        _ if force_raw => DaySource::Raw,
        DaySource::Aggregates { .. } if partial && partial_aggregates_need_raw => DaySource::Raw,
        other => other,
    }
}

/// Flags of [`matching_day_source`] for one report read: the numerator and
/// the denominator of a conversion pass the same pair, so they read each day
/// from the same source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DaySourceRule {
    pub force_raw: bool,
    pub partial_aggregates_need_raw: bool,
}

impl DaySourceRule {
    /// Goal cells have no 15-minute rollup: a partial aggregate day reads raw,
    /// and a form that needs past raw reads every day raw (3-05 S3).
    pub fn goals(past_raw: bool) -> Self {
        Self {
            force_raw: past_raw,
            partial_aggregates_need_raw: true,
        }
    }

    /// Overview KPI. A partial aggregate day (today before `now`, the paired
    /// day before `until`) reads raw with `accepted_at < cut`: `agg_15m`
    /// has no visitors and cuts at the bucket start, while visitors and
    /// visits count the very events before the cut (metrics.md «Сравнение
    /// периодов»). With `goal_id` in the project timezone the goals rule, so
    /// `visitors` is the conversion denominator of the very days the goal
    /// cells come from. In a foreign timezone there is no conversion
    /// (`visitors` is null), so the KPI does not change with `goal_id`.
    pub fn overview(with_goal: bool, matches_project_timezone: bool, past_raw: bool) -> Self {
        Self::goals(with_goal && matches_project_timezone && past_raw)
    }

    /// Goal cells. In the project timezone they follow [`Self::goals`]; in a
    /// foreign one they are grouped by the report's local dates of
    /// `accepted_at`, which only `events_raw FINAL` has (metrics.md «Периоды
    /// и timezone»; ADR-0006 §7 «разбивки в чужой timezone»): every day raw.
    pub fn goal_cells(matches_project_timezone: bool, past_raw: bool) -> Self {
        if matches_project_timezone {
            Self::goals(past_raw)
        } else {
            Self {
                force_raw: true,
                partial_aggregates_need_raw: true,
            }
        }
    }
}

/// Whether a day of the plan needs a raw read for reports; `partial` — the
/// day is cut by `until`.
pub fn day_needs_raw(
    day: &DayPlan,
    partial: bool,
    partial_aggregates_need_raw: bool,
    force_raw: bool,
) -> bool {
    matches!(
        matching_day_source(day.source, partial, force_raw, partial_aggregates_need_raw),
        DaySource::Raw
    )
}

/// Previous period needs raw before `raw_floor` → comparison `raw_not_retained`.
/// `until_day` — the date its `until` falls on, by the report's day
/// boundaries (`DayBounds::until_day`).
pub fn comparison_raw_before_floor(
    plan: &PeriodPlan,
    until_day: Option<NaiveDate>,
    raw_floor: Option<NaiveDate>,
    partial_aggregates_need_raw: bool,
    force_raw: bool,
) -> bool {
    let Some(floor) = raw_floor else {
        return false;
    };
    plan.days.iter().any(|day| {
        day.date < floor
            && day_needs_raw(
                day,
                until_day == Some(day.date),
                partial_aggregates_need_raw,
                force_raw,
            )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn cursor(epoch: u32, txid: u64, seq: i64) -> SourceCursor {
        SourceCursor { epoch, txid, seq }
    }

    #[test]
    fn overview_with_goal_reads_partial_aggregate_day_like_goal_cells() {
        let aggregates = DaySource::Aggregates {
            metrics_v: CURRENT_METRICS_V,
        };
        let source = |rule: DaySourceRule, partial: bool| {
            matching_day_source(
                aggregates,
                partial,
                rule.force_raw,
                rule.partial_aggregates_need_raw,
            )
        };
        // A partial aggregate day reads raw up to its cut (`agg_15m` has no
        // visitors and cuts at the bucket start); a whole one stays.
        let plain = DaySourceRule::overview(false, true, true);
        assert_eq!(source(plain, true), DaySource::Raw);
        assert_eq!(source(plain, false), aggregates);
        // With goal_id: exactly the goals rule, numerator and denominator alike.
        for past_raw in [false, true] {
            let with_goal = DaySourceRule::overview(true, true, past_raw);
            assert_eq!(with_goal, DaySourceRule::goals(past_raw));
            assert_eq!(with_goal, DaySourceRule::goal_cells(true, past_raw));
            assert_eq!(source(with_goal, true), DaySource::Raw);
            let full_day = if past_raw { DaySource::Raw } else { aggregates };
            assert_eq!(source(with_goal, false), full_day);
        }
    }

    #[test]
    fn foreign_timezone_goal_keeps_kpi_sources_and_reads_goal_cells_raw() {
        for past_raw in [false, true] {
            // KPI with and without goal_id read the same days the same way.
            assert_eq!(
                DaySourceRule::overview(true, false, past_raw),
                DaySourceRule::overview(false, false, past_raw)
            );
            // Goal cells by report dates come from raw only.
            let cells = DaySourceRule::goal_cells(false, past_raw);
            assert!(cells.force_raw);
            assert_eq!(
                matching_day_source(
                    DaySource::Aggregates {
                        metrics_v: CURRENT_METRICS_V
                    },
                    false,
                    cells.force_raw,
                    cells.partial_aggregates_need_raw,
                ),
                DaySource::Raw
            );
        }
    }

    #[test]
    fn dirty_day_reads_raw() {
        let marker = AggDayMarker {
            metrics_v: CURRENT_METRICS_V,
            source: cursor(1, 10, 1),
            events: 100,
        };
        let source = route_day(
            d(2026, 11, 10),
            Some(d(2026, 1, 1)),
            DayFacts {
                marker: Some(marker),
                max_dirty: Some(cursor(1, 11, 1)),
            },
        );
        assert_eq!(source, DaySource::Raw);
    }

    #[test]
    fn frozen_before_floor_uses_aggregates_only() {
        let marker = AggDayMarker {
            metrics_v: 1,
            source: cursor(1, 1, 1),
            events: 5,
        };
        let source = route_day(
            d(2025, 1, 1),
            Some(d(2026, 1, 1)),
            DayFacts {
                marker: Some(marker),
                max_dirty: Some(cursor(9, 9, 9)), // dirty ignored when frozen
            },
        );
        assert_eq!(source, DaySource::Aggregates { metrics_v: 1 });
    }

    #[test]
    fn frozen_missing_agg_is_empty_not_raw() {
        let source = route_day(d(2025, 1, 1), Some(d(2026, 1, 1)), DayFacts::default());
        assert_eq!(source, DaySource::Empty);
    }

    #[test]
    fn clean_current_marker_uses_aggregates() {
        let marker = AggDayMarker {
            metrics_v: CURRENT_METRICS_V,
            source: cursor(1, 20, 2),
            events: 50,
        };
        let source = route_day(
            d(2026, 11, 10),
            Some(d(2026, 1, 1)),
            DayFacts {
                marker: Some(marker),
                max_dirty: Some(cursor(1, 10, 1)),
            },
        );
        assert_eq!(
            source,
            DaySource::Aggregates {
                metrics_v: CURRENT_METRICS_V
            }
        );
    }

    #[test]
    fn legacy_metrics_v_on_frozen_day_is_flagged() {
        let mut facts = BTreeMap::new();
        facts.insert(
            d(2025, 6, 1),
            DayFacts {
                marker: Some(AggDayMarker {
                    metrics_v: 1, // current is 1; use 0 via casting would need different const
                    source: cursor(1, 1, 1),
                    events: 1,
                }),
                max_dirty: None,
            },
        );
        // Force a legacy marker by temporarily treating CURRENT as higher —
        // build period with metrics_v 0 stored as "legacy" via direct DaySource check.
        // For CURRENT_METRICS_V == 1, inject metrics_v 0:
        facts.insert(
            d(2025, 6, 2),
            DayFacts {
                marker: Some(AggDayMarker {
                    metrics_v: 0,
                    source: cursor(1, 1, 1),
                    events: 1,
                }),
                max_dirty: None,
            },
        );
        let plan = plan_period(
            Period {
                from: d(2025, 6, 1),
                to: d(2025, 6, 2),
            },
            Some(d(2026, 1, 1)),
            &facts,
        );
        assert_eq!(plan.legacy_metrics_v_days, vec![d(2025, 6, 2)]);
        assert!(!plan.needs_raw());
    }

    #[test]
    fn all_days_estimate_counts_aggregate_days_that_raw_estimate_skips() {
        let marker = |events| AggDayMarker {
            metrics_v: CURRENT_METRICS_V,
            source: cursor(1, 10, 1),
            events,
        };
        let mut facts = BTreeMap::new();
        // Ready aggregate day: routed to aggregates, still read raw by a funnel.
        facts.insert(
            d(2026, 11, 9),
            DayFacts {
                marker: Some(marker(15_000_000)),
                max_dirty: None,
            },
        );
        // Dirty day: routed to raw.
        facts.insert(
            d(2026, 11, 10),
            DayFacts {
                marker: Some(marker(6_000_000)),
                max_dirty: Some(cursor(1, 11, 1)),
            },
        );
        // 2026-11-11 has no marker (today / live): contributes 0.
        let period = Period {
            from: d(2026, 11, 9),
            to: d(2026, 11, 11),
        };
        let plan = plan_period(period, Some(d(2026, 1, 1)), &facts);

        assert_eq!(estimated_raw_rows(&plan, &facts), 6_000_000);
        assert_eq!(estimated_all_days_raw_rows(&plan, &facts), 21_000_000);
        let reject =
            crate::budget::check_raw_budget(period, estimated_all_days_raw_rows(&plan, &facts))
                .expect_err("over the 20M raw budget");
        assert_eq!(reject.code(), "range_too_large");
        assert!(reject.details().is_some(), "allowed_period in details");
    }

    #[test]
    fn missing_marker_after_floor_goes_raw() {
        assert_eq!(
            route_day(d(2026, 11, 10), Some(d(2026, 1, 1)), DayFacts::default()),
            DaySource::Raw
        );
    }

    #[test]
    fn comparison_raw_before_floor_for_breakdown_until_on_frozen_day() {
        let day = DayPlan {
            date: d(2026, 11, 11),
            source: DaySource::Aggregates { metrics_v: 1 },
        };
        let plan = PeriodPlan {
            days: vec![day],
            legacy_metrics_v_days: vec![],
        };
        let until_day = Some(d(2026, 11, 11));
        let floor = d(2026, 11, 12);
        assert!(comparison_raw_before_floor(
            &plan,
            until_day,
            Some(floor),
            true,  // breakdown
            false, // force_raw
        ));
        assert!(
            !comparison_raw_before_floor(&plan, until_day, Some(floor), false, false),
            "a rule without the partial-day raw keeps the aggregate"
        );
        assert!(
            !comparison_raw_before_floor(&plan, None, Some(floor), true, false),
            "a whole frozen day reads its aggregate"
        );
        assert!(
            comparison_raw_before_floor(&plan, None, Some(floor), false, true),
            "force_raw reads every aggregate day from F"
        );
    }

    /// Kyiv early morning: until's UTC calendar is D−1, analytic day is D.
    #[test]
    fn matching_day_cut_kyiv_until_uses_project_tz_date() {
        use chrono::TimeZone;

        let kyiv: Tz = "Europe/Kyiv".parse().unwrap();
        let day = d(2026, 11, 10);
        // 00:30 Kyiv on Nov 10 = 22:30Z Nov 9.
        let until = Utc.with_ymd_and_hms(2026, 11, 9, 22, 30, 0).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 10, 10, 0, 0).unwrap();
        let cut = matching_day_cut(day, Some(until), kyiv, now);
        assert!(cut.partial, "local day D is cut, not UTC D−1");
        assert_eq!(cut.cut, Some(until));

        let prev = matching_day_cut(d(2026, 11, 9), Some(until), kyiv, now);
        assert!(
            !prev.partial,
            "UTC calendar day of until is not analytic partial"
        );
        assert_eq!(prev.cut, None);
    }

    #[test]
    fn matching_day_source_force_raw_and_partial_align() {
        let agg = DaySource::Aggregates { metrics_v: 1 };
        assert_eq!(
            matching_day_source(agg, false, true, false),
            DaySource::Raw,
            "force_raw"
        );
        assert_eq!(
            matching_day_source(agg, true, false, true),
            DaySource::Raw,
            "goals/breakdown partial aggregate"
        );
        assert_eq!(
            matching_day_source(agg, true, false, false),
            agg,
            "overview keeps aggregates → agg_15m"
        );
    }
}

//! Window, plan, stop flags and freshness of the usage screen: what the
//! plan interface (2-03 `organization_plan_view`, `plan_version`, `plan`)
//! and the mirror heartbeat say, in the units of OpenAPI `Usage`.

use chrono::{DateTime, Duration, Utc};

use crate::notice::notice_point;

use super::UsageScreenError;

/// The mirror is stale when its newest heartbeat is older than this (N-23).
pub const MIRROR_STALE_AFTER: Duration = Duration::minutes(5);

/// `organization_plan_view.plan_kind` of the current version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanKind {
    Paid,
    Trial,
    Internal,
}

impl PlanKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "paid" => Some(Self::Paid),
            "trial" => Some(Self::Trial),
            "internal" => Some(Self::Internal),
            _ => None,
        }
    }
}

/// `Usage.window.kind`: a paid and the `internal` plan count a calendar
/// month UTC, a trial its own 30 days.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowKind {
    CalendarMonth,
    Trial,
}

impl WindowKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CalendarMonth => "calendar_month",
            Self::Trial => "trial",
        }
    }
}

/// The current window as `organization_plan_view` gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowInput {
    pub kind: PlanKind,
    pub start: DateTime<Utc>,
    /// Exclusive.
    pub end: DateTime<Utc>,
    /// `organization_plan_view.window_credit` of this window.
    pub credit: i64,
}

/// `Usage.window`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageWindow {
    pub kind: WindowKind,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl UsageWindow {
    pub(super) fn from_input(input: WindowInput) -> Result<Self, UsageScreenError> {
        if input.end <= input.start {
            return Err(UsageScreenError::EmptyWindow);
        }
        let kind = match input.kind {
            PlanKind::Trial => WindowKind::Trial,
            PlanKind::Paid | PlanKind::Internal => WindowKind::CalendarMonth,
        };
        Ok(Self {
            kind,
            start: input.start,
            end: input.end,
        })
    }
}

/// The version admission counts the window by (`limits_effective_at`), with
/// the tier name from `plan`. Nullable columns stay nullable: the `internal`
/// plan has no quota, stop point, grace or staging volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanTerms {
    pub plan_id: String,
    pub name: String,
    pub included_events: Option<i64>,
    pub stop_point_pct: Option<i32>,
    pub trusted_stop_pct: Option<i32>,
    pub tolerance: Option<i64>,
    pub staging_limit: Option<i64>,
}

/// `Usage.plan`, in events. Points are `Q × pct / 100` without the window's
/// credits: those are `Usage.credits`, shown apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsagePlan {
    pub id: String,
    pub name: String,
    pub included_events: Option<i64>,
    pub stop_point_events: Option<i64>,
    pub tolerance_events: Option<i64>,
    pub trusted_stop_point_events: Option<i64>,
    pub staging_limit_events: Option<i64>,
}

impl UsagePlan {
    pub fn from_terms(terms: PlanTerms) -> Self {
        let point = |pct: Option<i32>| {
            let (included, pct) = (terms.included_events?, pct?);
            Some(non_negative(notice_point(included, pct, 0)))
        };
        Self {
            stop_point_events: point(terms.stop_point_pct),
            trusted_stop_point_events: point(terms.trusted_stop_pct),
            included_events: terms.included_events.map(|q| q.max(0)),
            tolerance_events: terms.tolerance.map(|t| t.max(0)),
            staging_limit_events: terms.staging_limit.map(|s| s.max(0)),
            id: terms.plan_id,
            name: terms.name,
        }
    }
}

/// Wide points narrowed into the schema's non-negative integer.
fn non_negative(value: i128) -> i64 {
    i64::try_from(value.max(0)).unwrap_or(i64::MAX)
}

/// `Usage.stop_state`: the flags of the window's `quota_state` row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StopFlags {
    pub stopped: bool,
    pub trusted_stopped: bool,
    pub staging_stopped: bool,
}

impl StopFlags {
    /// The column's CHECK allows only these three; anything else is a
    /// schema drift the screen refuses rather than hides.
    pub(super) fn parse(stop_state: &[String]) -> Result<Self, UsageScreenError> {
        stop_state
            .iter()
            .try_fold(Self::default(), |flags, flag| match flag.as_str() {
                "stopped" => Ok(Self {
                    stopped: true,
                    ..flags
                }),
                "trusted_stopped" => Ok(Self {
                    trusted_stopped: true,
                    ..flags
                }),
                "staging_stopped" => Ok(Self {
                    staging_stopped: true,
                    ..flags
                }),
                _ => Err(UsageScreenError::UnknownStopFlag),
            })
    }
}

/// `Usage.updated_at` and `Usage.stale` (decision 0-27, N-23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Freshness {
    pub updated_at: Option<DateTime<Utc>>,
    pub stale: bool,
}

impl Freshness {
    /// `updated_at` is the window row's `mirrored_at`, else the newest
    /// heartbeat. Only the leader mirrors, so staleness is judged by the
    /// newest heartbeat of any instance: a leader change is not stale.
    pub fn of(
        mirrored_at: Option<DateTime<Utc>>,
        latest_flush: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            updated_at: mirrored_at.or(latest_flush),
            stale: latest_flush.is_none_or(|flushed| flushed < now - MIRROR_STALE_AFTER),
        }
    }
}

/// A trial window lasts this long from its start hour (metering.md).
pub const TRIAL_WINDOW: Duration = Duration::days(30);

/// «Окна нет» (metering.md, gate finding m3-04): the mirror window whose
/// rows the screen counts when the organization has no window. It is the
/// organization's last window (`organization_plan_view.last_window_start`)
/// if that window overlaps the current calendar month UTC; otherwise none,
/// and the counters are zeros. A trial window is `[start, +30 days)`, a paid
/// or `internal` one a calendar month.
pub fn windowless_mirror_start(
    last_window_start: Option<DateTime<Utc>>,
    last_is_trial: bool,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let start = last_window_start?;
    let end = if last_is_trial {
        start + TRIAL_WINDOW
    } else {
        crate::window_end_exclusive(crate::types::month_window_start(start))
    };
    let month = crate::types::month_window_start(now);
    let next_month = crate::window_end_exclusive(month);
    (start < next_month && end > month).then_some(start)
}

/// The hours `sealed` covers: the window's own hours, and without a window
/// the current calendar month UTC (metering.md «Экран потребления») — even
/// when the counters come from the last window (m3-04).
pub fn sealed_hours(
    window: Option<&WindowInput>,
    now: DateTime<Utc>,
) -> (DateTime<Utc>, DateTime<Utc>) {
    match window {
        Some(window) => (window.start, window.end),
        None => {
            let month = crate::types::month_window_start(now);
            (month, crate::window_end_exclusive(month))
        }
    }
}

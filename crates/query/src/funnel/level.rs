//! Visitor-day level search (metrics.md «Воронка»).
//!
//! Single pass with the «latest start per level» dynamic that metrics.md allows
//! as an alternative to restarting from every step-1 event. Equivalent to the
//! restart search because the window is monotone along the order key:
//! `t_eff` and the visit ordinal never decrease, so a later step-1 start
//! admits every future event an earlier start admits. Keeping only the latest
//! start that reached each level is therefore enough, and the work per
//! visitor-day is O(events × steps) instead of O(step-1 events × events × steps).

use chrono::{DateTime, Duration, Utc};
use metrilark_control::goal::{FunnelWindow, StepKind, StepMatch};
use metrilark_metrics::FunnelEvent;

const VISIT_GAP: Duration = Duration::minutes(30);

/// Event of one visitor-day after order-key sort and sessionization.
#[derive(Debug, Clone)]
pub(super) struct Sessionized<'a> {
    pub event: &'a FunnelEvent,
    pub t_eff: DateTime<Utc>,
    /// Visit ordinal within the visitor-day (0-based).
    pub visit: u32,
}

/// Same `t_eff` / 30-minute visit gap as `metrilark-metrics::sessionize`.
/// `group` must already be sorted by the order key.
pub(super) fn sessionize<'a>(group: &[&'a FunnelEvent]) -> Vec<Sessionized<'a>> {
    let mut out: Vec<Sessionized<'a>> = Vec::with_capacity(group.len());
    for event in group {
        let next = match out.last() {
            None => Sessionized {
                event,
                t_eff: event.t_raw,
                visit: 0,
            },
            Some(prev) => {
                let t_eff = prev.t_eff.max(event.t_raw);
                let visit = if t_eff - prev.t_eff > VISIT_GAP {
                    prev.visit.saturating_add(1)
                } else {
                    prev.visit
                };
                Sessionized {
                    event,
                    t_eff,
                    visit,
                }
            }
        };
        out.push(next);
    }
    out
}

pub(super) fn matches_step(event: &FunnelEvent, step: &StepMatch) -> bool {
    match step.kind {
        StepKind::Pageview => {
            event.name == "pageview"
                && step
                    .path
                    .as_deref()
                    .is_some_and(|path| event.path.as_str() == path)
        }
        // Funnel steps are browser-only (validated at save).
        StepKind::Event => {
            event.name != "pageview"
                && step
                    .name
                    .as_deref()
                    .is_some_and(|name| event.name.as_str() == name)
        }
    }
}

/// Window bounds are inclusive (metrics.md: `t_eff(e_k) − t_eff(e_1) ≤ 1 ч`).
pub(super) fn within_window(
    start: &Sessionized<'_>,
    candidate: &Sessionized<'_>,
    window: FunnelWindow,
) -> bool {
    match window {
        FunnelWindow::Day => true,
        FunnelWindow::Visit => candidate.visit == start.visit,
        FunnelWindow::OneHour => candidate.t_eff - start.t_eff <= Duration::hours(1),
        FunnelWindow::SixHours => candidate.t_eff - start.t_eff <= Duration::hours(6),
    }
}

/// Max level for one visitor-day; 0 if step 1 never fires.
///
/// `latest[k]` is the position of the latest step-1 start whose chain has
/// closed steps `1..=k+1` using events seen so far. Each event is tried
/// against steps in descending order, so it extends a chain by at most one
/// step and never serves as both `e_k` and `e_{k+1}` of the same chain.
pub(super) fn max_level(
    events: &[Sessionized<'_>],
    steps: &[StepMatch],
    window: FunnelWindow,
) -> usize {
    let Some(first_step) = steps.first() else {
        return 0;
    };
    let mut latest: Vec<Option<usize>> = vec![None; steps.len()];
    let mut best = 0usize;
    for (position, candidate) in events.iter().enumerate() {
        for k in (1..steps.len()).rev() {
            let Some(start) = latest[k - 1] else {
                continue;
            };
            if matches_step(candidate.event, &steps[k])
                && within_window(&events[start], candidate, window)
            {
                latest[k] = Some(start);
                best = best.max(k + 1);
            }
        }
        if matches_step(candidate.event, first_step) {
            latest[0] = Some(position);
            best = best.max(1);
        }
        if best == steps.len() {
            break;
        }
    }
    best
}

//! «Два закрытых окна подряд выше 100 %» (metering.md «Экран потребления»,
//! decision 0-27, gate finding N-26): the ledger snapshots of closed paid
//! windows (`quota_window_close`) decide whether an organization is offered
//! an upgrade. Trial and `internal` windows have no snapshot, so they never
//! take part.
use chrono::{DateTime, Utc};

/// One `quota_window_close` row of an organization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedWindow {
    pub window_start: DateTime<Utc>,
    pub window_end: DateTime<Utc>,
    pub plan_id: String,
    pub over_100: bool,
}

/// The second window when the organization's two latest closed windows are
/// adjacent (`prev.window_end = next.window_start`), both above 100 % and on
/// the same plan; its `window_start` keys the one `quota_notice` letter for
/// that pair. Any order of rows; None otherwise.
pub fn upgrade_suggest_window(closed: &[ClosedWindow]) -> Option<&ClosedWindow> {
    let mut latest: Vec<&ClosedWindow> = closed.iter().collect();
    latest.sort_by_key(|window| std::cmp::Reverse(window.window_start));
    let [next, prev, ..] = latest.as_slice() else {
        return None;
    };
    let suggested = prev.window_end == next.window_start
        && prev.over_100
        && next.over_100
        && prev.plan_id == next.plan_id;
    suggested.then_some(*next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn month(month: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, month, 1, 0, 0, 0).unwrap()
    }

    fn closed(from: u32, to: u32, plan: &str, over_100: bool) -> ClosedWindow {
        ClosedWindow {
            window_start: month(from),
            window_end: month(to),
            plan_id: plan.to_owned(),
            over_100,
        }
    }

    #[test]
    fn two_adjacent_windows_over_100_on_one_plan_suggest_once_keyed_by_the_second() {
        let pair = [closed(10, 11, "start", true), closed(9, 10, "start", true)];
        assert_eq!(
            upgrade_suggest_window(&pair).map(|w| w.window_start),
            Some(month(10))
        );
        let older_first = [closed(9, 10, "start", true), closed(10, 11, "start", true)];
        assert_eq!(
            upgrade_suggest_window(&older_first).map(|w| w.window_start),
            Some(month(10))
        );
    }

    #[test]
    fn only_the_two_latest_windows_count() {
        // An earlier pair over 100 % does not count once the latest is under it.
        let rows = [
            closed(8, 9, "start", true),
            closed(9, 10, "start", true),
            closed(10, 11, "start", false),
        ];
        assert_eq!(upgrade_suggest_window(&rows), None);
        let rows = [
            closed(8, 9, "start", false),
            closed(9, 10, "start", true),
            closed(10, 11, "start", true),
        ];
        assert_eq!(
            upgrade_suggest_window(&rows).map(|w| w.window_start),
            Some(month(10))
        );
    }

    #[test]
    fn a_gap_a_plan_change_or_a_single_window_suggests_nothing() {
        let gap = [closed(8, 9, "start", true), closed(10, 11, "start", true)];
        assert_eq!(upgrade_suggest_window(&gap), None);
        let upgraded = [closed(9, 10, "start", true), closed(10, 11, "growth", true)];
        assert_eq!(upgrade_suggest_window(&upgraded), None);
        assert_eq!(
            upgrade_suggest_window(&[closed(10, 11, "start", true)]),
            None
        );
        assert_eq!(upgrade_suggest_window(&[]), None);
        let first_under = [closed(9, 10, "start", false), closed(10, 11, "start", true)];
        assert_eq!(upgrade_suggest_window(&first_under), None);
    }
}

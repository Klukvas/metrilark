//! `data_gaps` coverage and response list (metrics.md «Разрывы данных»).

use chrono::{DateTime, Utc};

/// Closed reason set from OpenAPI `DataGap.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum GapReason {
    RestoreBackupOlderThanReplay,
    JournalNewEpoch,
}

impl GapReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RestoreBackupOlderThanReplay => "restore_backup_older_than_replay",
            Self::JournalNewEpoch => "journal_new_epoch",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "restore_backup_older_than_replay" => Some(Self::RestoreBackupOlderThanReplay),
            "journal_new_epoch" => Some(Self::JournalNewEpoch),
            _ => None,
        }
    }
}

/// Half-open gap `[from, to)` on the `accepted_at` axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataGap {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    pub reason: GapReason,
    pub in_comparison: bool,
}

/// Half-open interval `[start, end)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interval {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl Interval {
    pub fn is_empty(self) -> bool {
        self.start >= self.end
    }

    pub fn overlaps(self, other: Interval) -> bool {
        self.start < other.end && other.start < self.end
    }
}

/// Merge adjacent/overlapping gaps that share a reason (metrics.md order:
/// merge over the whole environment first, then select by intersection).
pub fn merge_gaps(
    mut gaps: Vec<(DateTime<Utc>, DateTime<Utc>, GapReason)>,
) -> Vec<(DateTime<Utc>, DateTime<Utc>, GapReason)> {
    gaps.sort_by(|a, b| a.2.cmp(&b.2).then(a.0.cmp(&b.0)).then(a.1.cmp(&b.1)));
    let mut out: Vec<(DateTime<Utc>, DateTime<Utc>, GapReason)> = Vec::new();
    for (from, to, reason) in gaps {
        if from >= to {
            continue;
        }
        if let Some(last) = out.last_mut()
            && last.2 == reason
            && from <= last.1
        {
            if to > last.1 {
                last.1 = to;
            }
            continue;
        }
        out.push((from, to, reason));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)));
    out
}

/// Whether union of half-open gaps covers `I` completely (cursor walk).
pub fn covers(interval: Interval, gaps: &[(DateTime<Utc>, DateTime<Utc>, GapReason)]) -> bool {
    if interval.is_empty() {
        return false;
    }
    let mut cursor = interval.start;
    let end = interval.end;
    let mut ordered: Vec<_> = gaps.iter().copied().filter(|(f, t, _)| *f < *t).collect();
    ordered.sort_by_key(|(f, _, _)| *f);
    for (from, to, _) in ordered {
        if from > cursor {
            return false;
        }
        if to > cursor {
            cursor = to;
        }
        if cursor >= end {
            return true;
        }
    }
    cursor >= end
}

/// Select gaps intersecting `I` and/or comparison `I′` for the response list.
pub fn select_for_report(
    merged: &[(DateTime<Utc>, DateTime<Utc>, GapReason)],
    current: Interval,
    comparison: Option<Interval>,
) -> Vec<DataGap> {
    let mut out = Vec::new();
    for &(from, to, reason) in merged {
        let gap = Interval {
            start: from,
            end: to,
        };
        let in_current = !current.is_empty() && gap.overlaps(current);
        let in_prev = comparison.is_some_and(|c| !c.is_empty() && gap.overlaps(c));
        if !in_current && !in_prev {
            continue;
        }
        out.push(DataGap {
            from,
            to,
            reason,
            in_comparison: in_prev && !in_current,
        });
    }
    out.sort_by(|a, b| a.from.cmp(&b.from).then(a.reason.cmp(&b.reason)));
    out
}

/// Envelope `data_gaps`: `from`/`to` instants, `reason`, and `in_comparison`
/// only when the gap touches the comparison interval alone.
pub fn data_gaps_json(gaps: &[DataGap]) -> serde_json::Value {
    gaps.iter()
        .map(|gap| {
            let mut row = serde_json::json!({
                "from": crate::clock::report_instant(gap.from),
                "to": crate::clock::report_instant(gap.to),
                "reason": gap.reason.as_str(),
            });
            if gap.in_comparison {
                row["in_comparison"] = serde_json::json!(true);
            }
            row
        })
        .collect()
}

/// True when metrics for the interval must be null with `data_unavailable`.
pub fn interval_unavailable(
    interval: Interval,
    merged: &[(DateTime<Utc>, DateTime<Utc>, GapReason)],
) -> bool {
    covers(interval, merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn ts(h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 10, 0, 0, 0).unwrap() + chrono::Duration::hours(h as i64)
    }

    #[test]
    fn adjacent_same_reason_merges() {
        let merged = merge_gaps(vec![
            (ts(0), ts(6), GapReason::JournalNewEpoch),
            (ts(6), ts(12), GapReason::JournalNewEpoch),
        ]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0], (ts(0), ts(12), GapReason::JournalNewEpoch));
    }

    #[test]
    fn different_reasons_stay_separate() {
        let merged = merge_gaps(vec![
            (ts(0), ts(6), GapReason::JournalNewEpoch),
            (ts(6), ts(12), GapReason::RestoreBackupOlderThanReplay),
        ]);
        assert_eq!(merged.len(), 2);
        assert!(covers(
            Interval {
                start: ts(0),
                end: ts(12)
            },
            &merged
        ));
    }

    #[test]
    fn hole_prevents_full_cover() {
        let gaps = [(ts(0), ts(5), GapReason::JournalNewEpoch)];
        assert!(!covers(
            Interval {
                start: ts(0),
                end: ts(10)
            },
            &gaps
        ));
    }

    #[test]
    fn gap_covers_i_marks_unavailable() {
        let merged = merge_gaps(vec![(ts(0), ts(24), GapReason::JournalNewEpoch)]);
        let i = Interval {
            start: ts(0),
            end: ts(24),
        };
        assert!(interval_unavailable(i, &merged));
        let listed = select_for_report(&merged, i, None);
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].in_comparison);
    }

    #[test]
    fn comparison_only_gap_flag() {
        let merged = [(ts(0), ts(3), GapReason::JournalNewEpoch)];
        let current = Interval {
            start: ts(10),
            end: ts(20),
        };
        let prev = Interval {
            start: ts(0),
            end: ts(5),
        };
        let listed = select_for_report(&merged, current, Some(prev));
        assert_eq!(listed.len(), 1);
        assert!(listed[0].in_comparison);
    }
}

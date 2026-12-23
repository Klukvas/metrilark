//! Date changes of every chrono-tz zone, checked against the 15-minute grid.
//!
//! ADR-0006 «Проверка» (decision 0-27): for each zone, every UTC instant in
//! 2020–2037 at which the local date changes must be a multiple of 15 minutes.
//! Transitions inside one local date do not matter. Run by
//! `scripts/ci/tzdata_offsets.py`, which compares the result with PostgreSQL
//! and ClickHouse and builds the timezone allow-list; ingestion computes the
//! analytic day with this crate (ticket 2-02), so its tz data is the one that
//! counts on the Rust side.
//!
//! Prints one JSON object to stdout: the embedded IANA release and, for every
//! zone name, the list of off-grid date changes (empty means the zone passes).
//! Exits 1 when the control zone is not flagged, so a broken check cannot pass.

use std::collections::BTreeMap;
use std::io::Write;
use std::process::ExitCode;

use chrono::{DateTime, Offset, TimeZone};
use chrono_tz::Tz;

/// 2020-01-01T00:00:00Z and 2038-01-01T00:00:00Z.
const START: i64 = 1_577_836_800;
const END: i64 = 2_145_916_800;
const QUARTER_HOUR: i64 = 900;
const DAY: i64 = 86_400;
const SCAN_STEP: i64 = 3_600;
/// Monrovia kept −0:44:30 until 1972: its midnights are off the grid.
const CONTROL_ZONE: Tz = chrono_tz::Africa::Monrovia;
const CONTROL_START: i64 = -315_619_200; // 1960-01-01
const CONTROL_END: i64 = 126_230_400; // 1974-01-01
/// Problems kept per zone; the count is reported in full.
const MAX_DETAILS: usize = 5;

fn offset_at(tz: Tz, instant: i64) -> Option<i64> {
    let utc = DateTime::from_timestamp(instant, 0)?.naive_utc();
    Some(i64::from(
        tz.offset_from_utc_datetime(&utc).fix().local_minus_utc(),
    ))
}

/// First instant in `(low, high]` whose offset differs from the one at `low`.
fn bisect(tz: Tz, mut low: i64, mut high: i64, before: i64) -> Option<i64> {
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        if offset_at(tz, middle)? == before {
            low = middle;
        } else {
            high = middle;
        }
    }
    Some(high)
}

/// Offset changes in `(start, end)`: `(instant, offset before, offset after)`.
/// A transition exactly at `end` belongs to the next range, as in the Python
/// reader of `scripts/ci/tzdata_offsets.py`. A scan step of one hour misses
/// only a pair of transitions less than an hour apart that cancel each other
/// out, which no zone has had since 2020.
fn transitions(tz: Tz, start: i64, end: i64) -> Option<Vec<(i64, i64, i64)>> {
    let last = end - 1;
    let mut found = Vec::new();
    let mut moment = start;
    let mut offset = offset_at(tz, moment)?;
    while moment < last {
        let next = (moment + SCAN_STEP).min(last);
        let next_offset = offset_at(tz, next)?;
        if next_offset == offset {
            moment = next;
            continue;
        }
        let at = bisect(tz, moment, next, offset)?;
        let after = offset_at(tz, at)?;
        found.push((at, offset, after));
        moment = at;
        offset = after;
    }
    Some(found)
}

fn local_date(instant: i64, offset: i64) -> i64 {
    (instant + offset).div_euclid(DAY)
}

/// Off-grid UTC instants in `[start, end)` at which the local date changes,
/// given the offset at `start` and the offset changes after it. Within one
/// offset the date changes at local midnights, 86400·k − offset, on the grid
/// exactly when the offset is; at a transition it changes when the local
/// dates just before and at the instant differ.
fn problems(first_offset: i64, changes: &[(i64, i64, i64)], start: i64, end: i64) -> Vec<String> {
    let mut found = Vec::new();
    let mut interval_start = start;
    let mut offset = first_offset;
    let boundaries = changes
        .iter()
        .map(|&(at, _, after)| (at, Some(after)))
        .chain([(end, None)]);
    for (interval_end, next_offset) in boundaries {
        // A midnight exactly at a transition is the transition's business.
        let local = interval_start + offset;
        let at_range_start = interval_start == start && local.rem_euclid(DAY) == 0;
        let has_midnight =
            at_range_start || (local.div_euclid(DAY) + 1) * DAY - offset < interval_end;
        if has_midnight && offset.rem_euclid(QUARTER_HOUR) != 0 {
            found.push(format!(
                "midnight under offset {offset}s from {interval_start}"
            ));
        }
        if let Some(after) = next_offset {
            let changes_date =
                local_date(interval_end - 1, offset) != local_date(interval_end, after);
            if changes_date && interval_end.rem_euclid(QUARTER_HOUR) != 0 {
                found.push(format!("date changes at transition {interval_end}"));
            }
            interval_start = interval_end;
            offset = after;
        }
    }
    found
}

fn date_change_problems(tz: Tz, start: i64, end: i64) -> Result<Vec<String>, String> {
    let name = tz.name();
    let out_of_range = || format!("{name}: offset lookup out of range");
    let changes = transitions(tz, start, end).ok_or_else(out_of_range)?;
    let first_offset = offset_at(tz, start).ok_or_else(out_of_range)?;
    Ok(problems(first_offset, &changes, start, end))
}

fn main() -> ExitCode {
    let control = match date_change_problems(CONTROL_ZONE, CONTROL_START, CONTROL_END) {
        Ok(problems) => problems,
        Err(error) => {
            eprintln!("tz_grid: {error}");
            return ExitCode::FAILURE;
        }
    };
    if control.is_empty() {
        eprintln!(
            "tz_grid: control failed, Africa/Monrovia before 1972 must have off-grid midnights"
        );
        return ExitCode::FAILURE;
    }

    let mut zones = BTreeMap::new();
    for tz in chrono_tz::TZ_VARIANTS {
        let problems = match date_change_problems(tz, START, END) {
            Ok(problems) => problems,
            Err(error) => vec![error],
        };
        let count = problems.len();
        let mut details: Vec<String> = problems.into_iter().take(MAX_DETAILS).collect();
        if count > MAX_DETAILS {
            details.push(format!("and {} more", count - MAX_DETAILS));
        }
        zones.insert(tz.name().to_owned(), details);
    }
    let report = serde_json::json!({
        "iana": chrono_tz::IANA_TZDB_VERSION,
        "control": control.len(),
        "zones": zones,
    });
    let mut stdout = std::io::stdout().lock();
    if let Err(error) = writeln!(stdout, "{report}") {
        eprintln!("tz_grid: cannot write the report: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn casey_changes_dates_on_the_grid() {
        // 1-02 flagged Casey's 16:01 UTC transitions; they happen inside a
        // local date, so the property of decision 0-27 holds.
        let problems = date_change_problems(chrono_tz::Antarctica::Casey, START, END);
        assert_eq!(problems, Ok(Vec::new()));
    }

    #[test]
    fn monrovia_before_1972_is_flagged() {
        let problems = date_change_problems(CONTROL_ZONE, CONTROL_START, CONTROL_END);
        assert!(problems.is_ok_and(|p| !p.is_empty()));
    }

    #[test]
    fn berlin_dst_changes_are_found() {
        let found = transitions(chrono_tz::Europe::Berlin, START, START + 365 * DAY);
        // 2020-03-29T01:00Z and 2020-10-25T01:00Z.
        assert_eq!(
            found.map(|t| t.iter().map(|x| x.0).collect::<Vec<_>>()),
            Some(vec![1_585_443_600, 1_603_587_600])
        );
    }

    // Synthetic ranges for the transition branch, which no real zone uses in
    // 2020–2037: day 0 starts at 0, offsets are on the grid unless stated.
    const H: i64 = 3_600;

    #[test]
    fn forward_jump_across_midnight_off_the_grid_is_flagged() {
        // 23:00:30 local (offset 0) jumps to 00:00:30 next day (offset +1 h).
        let at = DAY - H + 30;
        assert_eq!(
            problems(0, &[(at, 0, H)], 0, 3 * DAY),
            vec![format!("date changes at transition {at}")]
        );
    }

    #[test]
    fn backward_jump_across_midnight_off_the_grid_is_flagged() {
        // 00:30:30 local (offset +1 h) falls back to 23:30:30 the day before.
        let at = DAY - H + 1_830;
        let found = problems(H, &[(at, H, 0)], 0, 3 * DAY);
        assert!(
            found.contains(&format!("date changes at transition {at}")),
            "{found:?}"
        );
    }

    #[test]
    fn off_grid_transition_within_one_date_is_fine() {
        // 02:00:30 local becomes 03:00:30 the same day.
        assert_eq!(
            problems(0, &[(2 * H + 30, 0, H)], 0, 3 * DAY),
            Vec::<String>::new()
        );
    }

    #[test]
    fn off_grid_offset_without_a_midnight_is_fine() {
        // −0:44:30 holds from 02:00 to 20:00 UTC only: no local midnight.
        let off = -2_670;
        assert_eq!(
            problems(0, &[(2 * H, 0, off), (20 * H, off, 0)], 0, DAY),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_transition_at_end_belongs_to_the_next_range() {
        // Berlin switches at 2020-03-29T01:00Z: found when it is the last
        // second of the range, left out when the range ends there.
        let at = 1_585_443_600;
        let first = |end| {
            transitions(chrono_tz::Europe::Berlin, START, end).map(|t| t.first().map(|x| x.0))
        };
        assert_eq!(first(at + 1), Some(Some(at)));
        assert_eq!(first(at), Some(None));
    }
}

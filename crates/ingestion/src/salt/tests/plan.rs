//! The pure plan: what to create and delete at a given instant.
use super::super::{overdue, plan};
use crate::time::local_day_start;
use chrono::{DateTime, Duration, LocalResult, NaiveDate, NaiveTime, Utc};
use chrono_tz::Tz;
use std::collections::BTreeSet;

/// Zones of `config/timezones.allow` whose clocks jump forward across local
/// midnight, so one date a year has no 00:00.
const MIDNIGHT_GAP_ZONES: [&str; 5] = [
    "Africa/Cairo",
    "America/Santiago",
    "Asia/Beirut",
    "America/Havana",
    "Atlantic/Azores",
];

fn utc(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("instant")
        .with_timezone(&Utc)
}

fn day(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("date")
}

fn zone(name: &str) -> Tz {
    name.parse().expect("zone of the bundled tz database")
}

fn only(name: &str) -> BTreeSet<String> {
    BTreeSet::from([name.to_owned()])
}

/// Dates of 2027 whose local 00:00 does not exist, read from the bundled tz
/// database rather than from a list that a tzdata update would outdate.
fn dates_without_midnight(tz: Tz) -> Vec<NaiveDate> {
    day(2027, 1, 1)
        .iter_days()
        .take(365)
        .filter(|date| {
            matches!(
                date.and_time(NaiveTime::MIN).and_local_timezone(tz),
                LocalResult::None
            )
        })
        .collect()
}

/// The first instant of a date whose midnight is skipped: the second after
/// the last second of the date before it.
fn first_instant_after_the_jump(tz: Tz, date: NaiveDate) -> DateTime<Utc> {
    let last = date
        .pred_opt()
        .and_then(|before| before.and_hms_opt(23, 59, 59))
        .expect("previous date")
        .and_local_timezone(tz)
        .single()
        .expect("the second before the jump exists once")
        .with_timezone(&Utc);
    let start = last + Duration::seconds(1);
    assert_eq!(
        last.with_timezone(&tz).date_naive(),
        date.pred_opt().unwrap()
    );
    assert_eq!(start.with_timezone(&tz).date_naive(), date);
    start
}

#[test]
fn next_date_is_created_only_inside_the_hour_before_it() {
    let name = "UTC";
    let early = utc("2026-11-20T22:59:00Z");
    assert!(plan(early, &only(name), &[]).insert.is_empty());
    let due = utc("2026-11-20T23:00:00Z");
    assert_eq!(
        plan(due, &only(name), &[]).insert,
        vec![(name.to_owned(), day(2026, 11, 21))]
    );
    let stored = vec![(name.to_owned(), day(2026, 11, 21))];
    assert!(plan(due, &only(name), &stored).insert.is_empty());
}

#[test]
fn a_row_is_deleted_five_minutes_after_its_local_midnight() {
    let row = vec![("UTC".to_owned(), day(2026, 11, 20))];
    let before = utc("2026-11-21T00:04:59Z");
    assert!(plan(before, &BTreeSet::new(), &row).delete.is_empty());
    let after = utc("2026-11-21T00:05:00Z");
    assert_eq!(plan(after, &BTreeSet::new(), &row).delete, row);
}

#[test]
fn a_long_local_day_is_kept_until_its_own_midnight() {
    // Pacific/Pago_Pago is UTC−11. Local 2026-11-12 runs until
    // 2026-11-13T11:00:00Z, 35 hours after UTC midnight of that date.
    // A floor can already be using the salt; deleting at UTC+24h would
    // cut the analytic day short.
    let row = vec![("Pacific/Pago_Pago".to_owned(), day(2026, 11, 12))];
    let still_local = utc("2026-11-13T10:59:00Z");
    assert!(plan(still_local, &BTreeSet::new(), &row).delete.is_empty());
    let utc_day_plus_five = utc("2026-11-13T00:05:00Z");
    assert!(
        plan(utc_day_plus_five, &BTreeSet::new(), &row)
            .delete
            .is_empty()
    );
    let due = utc("2026-11-13T11:05:00Z");
    assert_eq!(plan(due, &BTreeSet::new(), &row).delete, row);
}

#[test]
fn the_bundled_tz_database_has_dates_without_a_local_midnight() {
    for name in MIDNIGHT_GAP_ZONES {
        let dates = dates_without_midnight(zone(name));
        assert!(!dates.is_empty(), "{name} has no skipped midnight in 2027");
        for date in dates {
            first_instant_after_the_jump(zone(name), date);
        }
    }
}

#[test]
fn a_row_before_a_skipped_midnight_is_deleted_five_minutes_after_the_jump() {
    for name in MIDNIGHT_GAP_ZONES {
        for skipped in dates_without_midnight(zone(name)) {
            let start = first_instant_after_the_jump(zone(name), skipped);
            let row = vec![(name.to_owned(), skipped.pred_opt().expect("date"))];
            let early = start + Duration::minutes(5) - Duration::seconds(1);
            assert!(
                plan(early, &BTreeSet::new(), &row).delete.is_empty(),
                "{name} {skipped}: deleted inside the usage window"
            );
            let due = start + Duration::minutes(5);
            assert_eq!(
                plan(due, &BTreeSet::new(), &row).delete,
                row,
                "{name} {skipped}: the row before the jump is never deleted"
            );
        }
    }
}

#[test]
fn the_date_after_a_skipped_midnight_is_created_inside_its_last_hour() {
    for name in MIDNIGHT_GAP_ZONES {
        for skipped in dates_without_midnight(zone(name)) {
            let start = first_instant_after_the_jump(zone(name), skipped);
            let expected = vec![(name.to_owned(), skipped)];
            let early = start - Duration::hours(1) - Duration::seconds(1);
            assert!(
                plan(early, &only(name), &[]).insert.is_empty(),
                "{name} {skipped}: created more than an hour ahead"
            );
            for now in [start - Duration::hours(1), start - Duration::seconds(1)] {
                assert_eq!(
                    plan(now, &only(name), &[]).insert,
                    expected,
                    "{name} {skipped}: the date without a midnight is not created ahead"
                );
                assert!(plan(now, &only(name), &expected).insert.is_empty());
            }
        }
    }
}

/// Every zone a project may be set to: the second column of the allow-list.
fn allowed_zones() -> BTreeSet<String> {
    include_str!("../../../../../config/timezones.allow")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_whitespace().nth(1))
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_day_start_shared_with_ingestion_is_the_first_instant_in_every_allowed_zone() {
    let zones = allowed_zones();
    assert!(
        zones.len() > 300,
        "the allow-list was not read: {}",
        zones.len()
    );
    for name in MIDNIGHT_GAP_ZONES {
        assert!(zones.contains(name), "{name} left the allow-list");
    }
    for name in &zones {
        let tz = zone(name);
        for date in day(2027, 1, 1).iter_days().take(365) {
            let start = local_day_start(date, tz).expect("the date exists in the zone");
            let just_before = start - Duration::seconds(1);
            assert_eq!(start.with_timezone(&tz).date_naive(), date, "{name} {date}");
            assert_eq!(
                just_before.with_timezone(&tz).date_naive(),
                date.pred_opt().expect("date"),
                "{name} {date}: the date started earlier than {start}"
            );
        }
    }
}

#[test]
fn a_row_before_a_repeated_midnight_is_deleted_after_the_first_one() {
    // Havana falls back from 01:00 to 00:00, so 00:00 of the 7th happens twice.
    let (name, date) = ("America/Havana", day(2027, 11, 7));
    let midnight = date.and_time(NaiveTime::MIN).and_local_timezone(zone(name));
    let LocalResult::Ambiguous(first, second) = midnight else {
        panic!("{name} {date} 00:00 is no longer ambiguous: {midnight:?}");
    };
    assert!(first < second);
    let row = vec![(name.to_owned(), date.pred_opt().expect("date"))];
    let due = first.with_timezone(&Utc) + Duration::minutes(5);
    assert!(
        plan(due - Duration::seconds(1), &BTreeSet::new(), &row)
            .delete
            .is_empty()
    );
    assert_eq!(plan(due, &BTreeSet::new(), &row).delete, row);
}

#[test]
fn a_zone_this_build_cannot_parse_is_deleted_late_rather_than_never() {
    // The latest end of a date anywhere is UTC−12: noon UTC of the next day.
    let row = vec![("Mars/Olympus_Mons".to_owned(), day(2027, 1, 10))];
    let early = utc("2027-01-11T12:04:59Z");
    assert!(plan(early, &BTreeSet::new(), &row).delete.is_empty());
    let due = utc("2027-01-11T12:05:00Z");
    assert_eq!(plan(due, &BTreeSet::new(), &row).delete, row);
    assert!(plan(due, &only("Mars/Olympus_Mons"), &[]).insert.is_empty());
}

#[test]
fn a_date_its_zone_skipped_altogether_ends_at_the_latest_possible_instant() {
    // Samoa crossed the date line: 2011-12-29 was followed by 2011-12-31, so
    // the 30th, where the 29th would end, never began in Pacific/Apia.
    let (name, date) = ("Pacific/Apia", day(2011, 12, 29));
    assert_eq!(local_day_start(day(2011, 12, 30), zone(name)), None);
    let row = vec![(name.to_owned(), date)];
    let early = utc("2011-12-30T12:04:59Z");
    assert!(plan(early, &BTreeSet::new(), &row).delete.is_empty());
    let due = utc("2011-12-30T12:05:00Z");
    assert_eq!(plan(due, &BTreeSet::new(), &row).delete, row);
}

#[test]
fn overdue_counts_from_an_hour_after_the_usage_window() {
    // UTC 2027-01-10 is used until 00:05Z of the 11th and must be gone by 01:05Z.
    let stale = ("UTC".to_owned(), day(2027, 1, 10));
    let fresh = ("UTC".to_owned(), day(2027, 1, 11));
    let rows = vec![stale.clone(), fresh.clone()];
    assert_eq!(
        overdue(utc("2027-01-11T01:05:00Z"), &rows),
        Duration::zero()
    );
    assert_eq!(
        overdue(utc("2027-01-11T01:20:01Z"), &rows),
        Duration::seconds(901)
    );
    assert_eq!(
        overdue(utc("2027-01-11T01:20:01Z"), &[fresh]),
        Duration::zero()
    );
    assert_eq!(overdue(utc("2027-01-11T01:20:01Z"), &[]), Duration::zero());
    // A row before a skipped midnight is overdue like any other.
    let cairo = [("Africa/Cairo".to_owned(), day(2027, 4, 29))];
    assert_eq!(
        overdue(utc("2027-04-29T23:20:00Z"), &cairo),
        Duration::minutes(15)
    );
}

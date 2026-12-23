//! Unit cases of the realtime rules no golden pins (3-10 S6 review m7, m8).

use crate::gaps::GapReason;
use crate::golden_harness::raw;
use crate::realtime::{RealtimeWindow, realtime_data, realtime_window, window_analytic_dates};
use chrono::{DateTime, Duration, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::json;

fn at(hour: u32, minute: u32, second: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 12, hour, minute, second)
        .unwrap()
}

#[test]
fn the_analytic_date_prune_holds_every_local_date_of_the_window() {
    // The extreme offsets (+14, −12) and a window across UTC midnight: the
    // local date of every window instant lies inside the pruned range.
    let zones: [Tz; 4] = [
        "Pacific/Kiritimati".parse().unwrap(),
        "Etc/GMT+12".parse().unwrap(),
        "Pacific/Pago_Pago".parse().unwrap(),
        "Europe/Kyiv".parse().unwrap(),
    ];
    for watermark in [at(0, 10, 44), at(23, 59, 59), at(12, 0, 0)] {
        let window = realtime_window(Some(watermark), watermark);
        let (first, last) = window_analytic_dates(window);
        for zone in zones {
            for minute in 0..=30 {
                let instant = window.from + Duration::minutes(minute);
                let local = instant.with_timezone(&zone).date_naive();
                assert!(
                    first <= local && local <= last,
                    "{zone} {instant}: {local} outside {first}..={last}"
                );
            }
        }
    }
}

#[test]
fn an_event_in_a_wholly_gapped_minute_counts_nowhere() {
    // S6-2 (OpenAPI RealtimeReport «по доступной части окна»): the minute
    // is null and its event is in neither top list, so the rows never sum
    // above the minutes. refrealtime.py ranks it — a 3-09 follow-up.
    let window = RealtimeWindow {
        from: at(12, 0, 0),
        to: at(12, 30, 0),
    };
    let counted = raw(None, "pageview", at(12, 1, 0), at(12, 1, 0), "/kept", "e1");
    let gapped = raw(
        None,
        "pageview",
        at(12, 5, 30),
        at(12, 5, 30),
        "/lost",
        "e2",
    );
    let gaps = [(at(12, 5, 0), at(12, 6, 0), GapReason::JournalNewEpoch)];
    let data = realtime_data(window, &[counted, gapped], Vec::new(), &gaps).expect("no visits");
    assert_eq!(data["pages"], json!([{"path": "/kept", "pageviews": 1}]));
    assert_eq!(
        data["sources"],
        json!([{"referrer_source": null, "pageviews": 1}])
    );
    assert_eq!(
        data["minutes"][5],
        json!({"minute": "2026-11-12T12:05:00Z", "pageviews": null, "reason": "data_unavailable"})
    );
    assert_eq!(data["minutes"][1]["pageviews"], 1);
}

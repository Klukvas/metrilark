#![allow(clippy::unwrap_used)]
use super::*;
use chrono::Duration;
use serde_json::json;
use uuid::Uuid;

fn fixture() -> (Projection, ArchivePlan) {
    let org = Uuid::new_v4();
    let first = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
    let days: Vec<_> = (0..3)
        .map(|d| {
            let day = first + Duration::days(d);
            VerifiedDay {
                day,
                object_key: super::super::object_key(day),
                sha256: [5; 32],
                usage: json!([{"organization_id":org,"environment_id":Uuid::new_v4(),"units":7}]),
                usage_rows: 1,
                adjustment_rows: 1,
            }
        })
        .collect();
    let projection = Projection(days.iter().map(|d| (d.day, digest(d).unwrap())).collect());
    (
        projection,
        ArchivePlan {
            days,
            totals: BTreeMap::from([(org, 21)]),
        },
    )
}

#[test]
fn the_worker_seal_selects_the_entire_remaining_suffix() {
    let (projection, mut plan) = fixture();
    for remaining in (1..=3).rev() {
        let end = last_hour(plan.days[0].day);
        *plan.totals.values_mut().next().unwrap() = remaining * 7;
        for at in [end - Duration::hours(24), end - Duration::hours(1)] {
            assert!(projection.matches(at, Some(&plan)));
            assert!(!projection.matches(at, None));
        }
        assert!(!projection.matches(end, Some(&plan)));
        assert_eq!(projection.matches(end, None), remaining == 1);
        plan.days.remove(0);
    }
    let end = last_hour(*projection.0.keys().next_back().unwrap());
    assert!(!projection.matches(end, Some(&plan)));
    assert!(projection.matches(end, None));
    assert!(!Projection(BTreeMap::new()).matches(end, None));
}

#[test]
fn even_an_unchanged_object_hash_cannot_authorize_rewritten_rows() {
    let (projection, expected) = fixture();
    let at = last_hour(expected.days[0].day) - Duration::hours(1);
    for case in 0..10 {
        let mut plan = expected.clone();
        let day = &mut plan.days[1];
        match case {
            0 => day.usage[0]["units"] = json!(9),
            1 => day.usage[0]["environment_id"] = json!(Uuid::new_v4()),
            2 => day.adjustment_rows += 1,
            3 => day.usage_rows += 1,
            4 => day.object_key.push('z'),
            5 => day.sha256[16] ^= 1,
            6 => plan.days.swap(0, 1),
            7 => {
                plan.days.remove(1);
            }
            8 => plan.totals.clear(),
            _ => {
                plan.days.pop();
            }
        }
        assert!(!projection.matches(at, Some(&plan)), "{case}");
    }
}

#[test]
fn the_partial_day_after_a_seal_cannot_be_omitted_at_the_lower_edge() {
    let (projection, plan) = fixture();
    let midnight = plan.days[0].day.and_hms_opt(0, 0, 0).unwrap().and_utc();
    assert!(projection.matches(midnight - Duration::hours(1), Some(&plan)));
    for behind in [2, 24, 25, 48, 400] {
        assert!(!projection.matches(midnight - Duration::hours(behind), Some(&plan)));
        assert!(!projection.matches(midnight - Duration::hours(behind), None));
    }
}

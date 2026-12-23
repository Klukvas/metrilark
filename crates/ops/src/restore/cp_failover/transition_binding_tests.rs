//! Step 10 of the hourly chain stands only for the billing resumes it
//! names: both must be written before it begins.
use super::*;

fn event(id: u128, seconds: i64, action: &str, details: Value) -> Row {
    Row {
        id: Uuid::from_u128(id),
        at: DateTime::UNIX_EPOCH + chrono::Duration::seconds(seconds),
        action: action.into(),
        details,
        operator: true,
    }
}

fn billing(times: [i64; 3]) -> Vec<Row> {
    let [write, timers, step] = times;
    vec![
        event(
            1,
            write,
            "maintenance.resume",
            json!({"job":"billing_write","changed":true}),
        ),
        event(
            2,
            timers,
            "maintenance.resume",
            json!({"job":"billing_timers","changed":true}),
        ),
        event(
            3,
            step,
            "restore.run",
            json!({"step":"10","result":{"reconciled":true,
            "exit_code":super::super::quarantine::RECONCILED,"pauses_released":2}}),
        ),
    ]
}

#[test]
fn step_10_counts_only_after_the_resumes_it_claims() {
    assert!(after_billing(&billing([1, 2, 3])).is_ok_and(<[Row]>::is_empty));
    for (case, times) in [
        ("begun with a resume", [1, 2, 2]),
        ("begun before a resume", [1, 3, 2]),
        ("resumes out of order", [2, 1, 3]),
    ] {
        assert_eq!(
            after_billing(&billing(times)).err(),
            Some(INVALID),
            "{case}"
        );
    }
    let mut rows = billing([1, 2, 3]);
    rows.remove(1);
    assert_eq!(after_billing(&rows).err(), Some(INVALID));
}

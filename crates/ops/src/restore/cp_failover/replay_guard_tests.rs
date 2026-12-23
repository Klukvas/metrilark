//! The `replay_already_done` decision over the audit rows of step 12, newest
//! first: the window of this restore (its step 1 row, or a later step 3a),
//! not the typed start time, says which complete `before_replay` counts.
use super::*;
use chrono::Duration;
use serde_json::json;
use uuid::Uuid;

const BACKUP: &str = "ch-1";

/// Step 1 of the current restore paused the jobs at this moment.
fn paused_at() -> DateTime<Utc> {
    DateTime::from_timestamp(1_790_000_000, 0).unwrap()
}

fn seconds(offset: i64) -> DateTime<Utc> {
    paused_at() + Duration::seconds(offset)
}

fn copy() -> Value {
    json!({
        "freeze_at":"2026-12-10T00:00:00Z","journal_epoch":1,"clickhouse_migration_version":5,
        "schema_fingerprint":"ab".repeat(32),"manifest_sha256":"cd".repeat(32),
        "checkpoint_sha256":"ef".repeat(32),
    })
}

fn complete(backup: &str, started_at: DateTime<Utc>) -> Value {
    let done = |name: &str, details: Value| json!({"name":name,"status":"done","details":details});
    json!({
        "phase":"before_replay","backup_id":backup,"started_at":started_at,
        "attempt":Uuid::new_v4(),"complete":true,"code":null,
        "sub_steps":[
            done("copy", copy()),
            done("load", json!({"container":"ch"})),
            done("registry", json!({"rounds":1,"mutations":0,"key_days_to_rebuild":0})),
            done("cursor_rollback", json!({"action":"kept","reason":"at_target"})),
            done("lost_tail", json!({"status":"not_needed","reason":"journal_unchanged"})),
        ],
    })
}

fn pending(result: &Value) -> Value {
    let mut prefix = result.clone();
    prefix["sub_steps"].as_array_mut().unwrap().truncate(1);
    prefix["pending"] = json!(true);
    prefix["complete"] = json!(false);
    prefix["code"] = json!("before_replay_pending");
    prefix
}

fn row(at: i64, result: Value) -> Evidence {
    Evidence {
        at: seconds(at),
        details: json!({"step":"12","result":result}),
    }
}

/// A finished `before_replay`: its pending row at `at`, the result after it,
/// newest first.
fn finished(backup: &str, started_at: DateTime<Utc>, at: i64) -> Vec<Evidence> {
    let result = complete(backup, started_at);
    vec![row(at + 1, result.clone()), row(at, pending(&result))]
}

/// The decision for a rerun typed with `typed`, the full audit history
/// given newest first: each read keeps the rows at or after its own bound.
fn refused(history: &[Evidence], typed: DateTime<Utc>, paused: Option<DateTime<Utc>>) -> bool {
    refused_after(history, typed, paused, None)
}

/// The same, with the newest step 3a row of either route at or after the
/// step 1 row (the audit query's own bound).
fn refused_after(
    history: &[Evidence],
    typed: DateTime<Utc>,
    step_1: Option<DateTime<Utc>>,
    salt_check: Option<DateTime<Utc>>,
) -> bool {
    let salt_check = salt_check.filter(|at| step_1.is_some_and(|step| *at >= step));
    let window = window_start(step_1, salt_check).map(|at| (at, history));
    replay_already_done(history, typed, window, BACKUP, &copy())
}

#[test]
fn restore_replay_guard_refuses_a_rerun_with_the_same_start_time() {
    let typed = seconds(-30);
    let history = finished(BACKUP, typed, 10);
    assert!(refused(&history, typed, Some(paused_at())));
    assert!(refused(&history, typed, None));
}

#[test]
fn restore_replay_guard_refuses_another_start_time_after_step_1() {
    let first = seconds(-30);
    let history = finished(BACKUP, first, 10);
    for typed in [seconds(-60), seconds(5), seconds(60)] {
        assert!(refused(&history, typed, Some(paused_at())), "{typed}");
        // Without step 1 only the typed start time is known, as before.
        assert!(!refused(&history, typed, None), "{typed}");
    }
}

#[test]
fn restore_replay_guard_ignores_the_complete_row_of_a_previous_restore() {
    let previous = finished(BACKUP, seconds(-500), -100);
    let typed = seconds(-30);
    assert!(!refused(&previous, typed, Some(paused_at())));
    // The same row as evidence of today's check, typed with its own start.
    assert!(refused(&previous, seconds(-500), Some(paused_at())));
}

#[test]
fn restore_replay_guard_ignores_an_incomplete_attempt() {
    let typed = seconds(-30);
    let result = complete(BACKUP, typed);
    let crashed = vec![row(10, pending(&result))];
    let mut failure = pending(&result);
    failure.as_object_mut().unwrap().remove("pending");
    failure["code"] = json!("offline");
    failure["sub_steps"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"registry","status":"failed","code":"offline"}));
    let failed = vec![row(11, failure), row(10, pending(&result))];
    for history in [crashed, failed] {
        assert!(!refused(&history, typed, Some(paused_at())));
        assert!(!refused(&history, seconds(60), Some(paused_at())));
    }
}

#[test]
fn restore_replay_guard_never_counts_preflight_rows() {
    let typed = seconds(-30);
    let preflight = json!({"phase":"before_replay_preflight","backup_id":BACKUP,
        "started_at":seconds(60),"complete":false,"code":"replay_already_done"});
    let mut history = vec![row(20, preflight)];
    history.extend(finished(BACKUP, typed, 10));
    assert!(refused(&history, seconds(60), Some(paused_at())));

    let mut renamed = finished(BACKUP, typed, 10);
    for evidence in &mut renamed {
        evidence.details["result"]["phase"] = json!("before_replay_preflight");
    }
    assert!(!refused(&renamed, typed, Some(paused_at())));
    assert!(!refused(&renamed, seconds(60), Some(paused_at())));
}

#[test]
fn restore_replay_guard_needs_this_copy_and_the_latest_attempt() {
    let typed = seconds(-30);
    let other = finished("ch-2", typed, 10);
    assert!(!refused(&other, seconds(60), Some(paused_at())));

    let mut superseded = vec![row(20, pending(&complete(BACKUP, seconds(15))))];
    superseded.extend(finished(BACKUP, typed, 10));
    assert!(!refused(&superseded, seconds(60), Some(paused_at())));
}

/// A promoted base keeps the step 1 row and the complete row of an earlier
/// restore of the same backup; the failover route writes its 3a later.
#[test]
fn restore_replay_guard_ignores_an_old_row_before_a_newer_step_3a() {
    let old_step_1 = Some(seconds(-1000));
    let old = finished(BACKUP, seconds(-1100), -900);
    for typed in [seconds(-10), seconds(60)] {
        assert!(!refused_after(&old, typed, old_step_1, Some(paused_at())));
        // The window from the old step 1 alone would refuse it.
        assert!(refused(&old, typed, old_step_1));
    }
}

#[test]
fn restore_replay_guard_refuses_a_row_after_the_newest_step_3a() {
    let old_step_1 = Some(seconds(-1000));
    let mut history = finished(BACKUP, seconds(-30), 10);
    history.extend(finished(BACKUP, seconds(-1100), -900));
    for typed in [seconds(-60), seconds(5), seconds(60)] {
        assert!(
            refused_after(&history, typed, old_step_1, Some(paused_at())),
            "{typed}"
        );
    }
}

#[test]
fn restore_replay_guard_opens_at_step_1_when_step_3a_is_older() {
    let older_salt_check = Some(seconds(-50));
    let previous = finished(BACKUP, seconds(-60), -40);
    assert!(!refused_after(
        &previous,
        seconds(60),
        Some(paused_at()),
        older_salt_check
    ));
    let current = finished(BACKUP, seconds(-30), 10);
    assert!(refused_after(
        &current,
        seconds(60),
        Some(paused_at()),
        older_salt_check
    ));
}

#[test]
fn restore_replay_guard_without_step_1_checks_only_the_typed_start() {
    let typed = seconds(-30);
    let history = finished(BACKUP, typed, 10);
    for salt_check in [None, Some(paused_at())] {
        assert!(refused_after(&history, typed, None, salt_check));
        assert!(!refused_after(&history, seconds(60), None, salt_check));
        assert!(!refused_after(&history, seconds(-60), None, salt_check));
    }
}

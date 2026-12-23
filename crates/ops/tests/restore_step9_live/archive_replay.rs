//! Step 12 receipts shared by the pause and archive transition tests.
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

pub(super) fn copy(backup: &str) -> Value {
    use metrilark_ops::restore::clickhouse::load::CopyDetails;
    let manifest = json!({"backup_id":backup,"store":"ch","details":{
        "freeze_at":"2026-12-10T00:00:00Z","clickhouse_migration_version":5,
        "mapping_v":1, "metrics_v":1,"schema_fingerprint":"ab".repeat(32),
        "ingest_checkpoint":{
            "activation_id":"00000000-0000-0000-0000-000000000001",
            "dataset_id":"00000000-0000-0000-0000-000000000002",
            "journal_epoch":1,"journal_txid":900,"journal_seq":41
        }
    }});
    CopyDetails::from_done(&manifest)
        .unwrap()
        .audit_identity(manifest.to_string().as_bytes())
}

pub(super) fn report(phase: &str, backup: &str, since: DateTime<Utc>) -> Value {
    let done = |name: &str, details: Value| json!({"name":name,"status":"done","details":details});
    let mut steps = vec![done("copy", copy(backup))];
    let registry = done(
        "registry",
        json!({"rounds":1,"mutations":0,"key_days_to_rebuild":0}),
    );
    if phase == "before_replay" {
        steps.extend([
            done("resume_checkpoint", json!({"matched":true})),
            json!({"name":"load","status":"skipped","reason":"not_requested"}),
            registry,
            done(
                "cursor_rollback",
                json!({"action":"kept","reason":"at_target"}),
            ),
            done(
                "lost_tail",
                json!({"status":"not_needed","reason":"journal_unchanged"}),
            ),
        ]);
    } else {
        assert_eq!(phase, "after_replay");
        let until = json!({"processed_until":since});
        let days = json!({"days":1});
        steps.extend([
            done("replay", until.clone()),
            registry,
            done("closed_days", json!({"closed_before_cut":1,"to_rebuild":1})),
            done("rebuild", days.clone()),
            done("replay_after_build", until.clone()),
            done("optimize_raw", days.clone()),
            done("verify_rebuilt", days),
            done("replay_before_audit", until),
        ]);
    }
    json!({"phase":phase,"backup_id":backup,"started_at":since,"complete":true,"code":null,"sub_steps":steps})
}

pub(super) fn pending(report: &Value) -> Value {
    let mut prefix = report.clone();
    prefix["sub_steps"].as_array_mut().unwrap().truncate(2);
    prefix["complete"] = json!(false);
    prefix["code"] = json!(format!("{}_pending", report["phase"].as_str().unwrap()));
    prefix
}

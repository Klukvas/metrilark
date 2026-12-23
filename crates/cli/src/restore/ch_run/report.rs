//! What one run of step 12 did, sub-step by sub-step: the JSON line on
//! stdout and the `restore.run` row carry the same document, so a refusal is
//! on record with its code next to the work that did go through.
use super::{Args, Phase};
use serde_json::{Value, json};

#[derive(Debug, Default)]
pub(super) struct Report {
    steps: Vec<Value>,
    /// The first refusal or failure: the exit code of the run.
    stopped: Option<&'static str>,
}

impl Report {
    pub fn done(&mut self, name: &str, details: Value) {
        self.steps
            .push(json!({"name": name, "status": "done", "details": details}));
    }

    /// Nothing to do, and why.
    pub fn skipped(&mut self, name: &str, reason: &str) {
        self.steps
            .push(json!({"name": name, "status": "skipped", "reason": reason}));
    }

    /// The sub-step lacks an input or a precondition; later sub-steps that do
    /// not depend on it still run.
    pub fn refused(&mut self, name: &str, code: &'static str) {
        self.steps
            .push(json!({"name": name, "status": "refused", "code": code}));
        self.stopped.get_or_insert(code);
    }

    /// The sub-step broke: the run stops here.
    pub fn failed(&mut self, name: &str, code: &'static str) -> &'static str {
        self.steps
            .push(json!({"name": name, "status": "failed", "code": code}));
        self.stopped.get_or_insert(code);
        code
    }

    /// `Some(code)` when the run is not complete.
    pub fn incomplete(&self) -> Option<&'static str> {
        self.stopped
    }

    pub fn copy(&self) -> Result<&Value, &'static str> {
        self.steps
            .first()
            .filter(|s| s["name"] == "copy" && s["status"] == "done")
            .and_then(|s| s.get("details"))
            .ok_or("restore_copy_unconfirmed")
    }

    pub fn pending(&self, args: &Args) -> Value {
        let mut document = self.to_json(args, true);
        document["complete"] = json!(false);
        document["code"] = json!(format!("{}_pending", args.phase.as_str()));
        document
    }

    pub fn to_json(&self, args: &Args, began_mutations: bool) -> Value {
        // A refusal before the pending record (e.g. replay already done)
        // cannot invalidate the previous successful rollback.
        let preflight = args.phase == Phase::BeforeReplay && !began_mutations;
        let phase = if preflight {
            "before_replay_preflight"
        } else {
            args.phase.as_str()
        };
        json!({
            "phase": phase,
            "backup_id": args.backup_id,
            "started_at": args.started_at,
            "complete": !preflight && self.stopped.is_none(),
            "code": self.stopped,
            "sub_steps": self.steps,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(phase: Phase) -> Args {
        Args {
            backup_id: "ch-1".into(),
            started_at: "2026-12-17T00:00:00Z".parse().expect("time"),
            phase,
            load: None,
        }
    }

    #[test]
    fn restore_before_replay_records_pending_before_invalidating_the_previous_run() {
        let before = args(Phase::BeforeReplay);
        let mut report = Report::default();
        let pending = report.pending(&before);
        assert_eq!(pending["phase"], "before_replay");
        assert_eq!(pending["complete"], false);
        assert_eq!(pending["started_at"], "2026-12-17T00:00:00Z");
        assert_eq!(pending["backup_id"], "ch-1");
        assert_eq!(report.to_json(&before, true)["complete"], true);

        report.refused("leader", "replay_already_done");
        let refused = report.to_json(&before, false);
        assert_eq!(refused["phase"], "before_replay_preflight");
        assert_eq!(refused["complete"], false);
    }

    #[test]
    fn restore_step12_report_keeps_the_first_stop_and_every_sub_step() {
        let mut report = Report::default();
        report.done("copy", json!({"freeze_at": "t"}));
        report.refused("cursor_rollback", "restore_cut_unavailable");
        report.refused("lost_tail", "lost_tail_proof_unavailable");
        assert_eq!(report.incomplete(), Some("restore_cut_unavailable"));
        let document = report.to_json(&args(Phase::BeforeReplay), true);
        assert_eq!(document["complete"], false);
        assert_eq!(document["code"], "restore_cut_unavailable");
        assert_eq!(document["sub_steps"].as_array().map(Vec::len), Some(3));
        assert_eq!(
            document["sub_steps"][2]["code"],
            "lost_tail_proof_unavailable"
        );
    }

    #[test]
    fn restore_step12_report_without_a_stop_is_complete() {
        let mut report = Report::default();
        report.done("registry", json!({}));
        report.skipped("load", "not_requested");
        assert_eq!(report.incomplete(), None);
        let document = report.to_json(&args(Phase::AfterReplay), false);
        assert_eq!(document["complete"], true);
        assert!(document["code"].is_null());
    }
}

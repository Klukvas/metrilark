//! Closed lifecycle events: static codes, numbers, hours and operation ids
//! only — no event data, SQL text or driver messages (as `GuardEvent`, S4).
//! The translation into the `tracing` catalogue belongs to 4-08.
use std::fmt::Write as _;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LifecycleEvent {
    RoundsDisabled {
        due_pairs: i64,
    },
    Started {
        timings: String,
    },
    LeafCreated {
        parent: &'static str,
        hour_us: i64,
    },
    /// Forward margin below 48 h on a parent (signal for 4-08).
    PartitionMarginLow {
        parent: &'static str,
        margin_minutes: i64,
    },
    /// A partition that is not a lifecycle UTC-hour leaf of journal_part.
    ForeignLeaf {
        parent: &'static str,
        oid: i64,
    },
    RoundStep {
        operation_id: Uuid,
        step: &'static str,
    },
    /// Readers older than the last permissible READ still live (retrying).
    DrainBlocked {
        operation_id: Uuid,
    },
    /// Privacy incident; `recorded`: an `incident` phase record was appended
    /// (only where a manifest exists). Proofs are kept in every case.
    Incident {
        operation_id: Option<Uuid>,
        reason: &'static str,
        recorded: bool,
    },
    /// Q1: `journal.privacy_close` stuck the admission flag.
    AdmissionClosed {
        reason: &'static str,
    },
    /// Q2: standby lag recorded an incident and left admission open.
    AdmissionLeftOpen {
        reason: &'static str,
    },
    RoundComplete {
        operation_id: Uuid,
        round_ms: i64,
        standby_ms: i64,
    },
    Paused {
        operation_id: Uuid,
    },
    KidCut {
        verdict: &'static str,
    },
    TombstoneOverdue {
        operation_id: Uuid,
    },
    StepFailed {
        step: &'static str,
        sqlstate: Option<String>,
    },
    /// An unfinished round whose event hour no candidate hour gives: it is
    /// not resumed, so an operator has to look at it.
    UnresolvedRound {
        operation_id: Uuid,
    },
}

impl LifecycleEvent {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::RoundsDisabled { .. } => "journal_lifecycle_rounds_disabled",
            Self::Started { .. } => "journal_lifecycle_started",
            Self::LeafCreated { .. } => "journal_lifecycle_leaf_created",
            Self::PartitionMarginLow { .. } => "journal_lifecycle_partition_margin_low",
            Self::ForeignLeaf { .. } => "journal_lifecycle_foreign_leaf",
            Self::RoundStep { .. } => "journal_lifecycle_round_step",
            Self::DrainBlocked { .. } => "journal_lifecycle_drain_blocked",
            Self::Incident { .. } => "journal_lifecycle_incident",
            Self::AdmissionClosed { .. } => "journal_lifecycle_admission_closed",
            Self::AdmissionLeftOpen { .. } => "journal_lifecycle_admission_left_open",
            Self::RoundComplete { .. } => "journal_lifecycle_round_complete",
            Self::Paused { .. } => "journal_lifecycle_paused",
            Self::KidCut { .. } => "journal_lifecycle_kid_cut",
            Self::TombstoneOverdue { .. } => "journal_readback_tombstone_overdue",
            Self::StepFailed { .. } => "journal_lifecycle_step_failed",
            Self::UnresolvedRound { .. } => "journal_lifecycle_unresolved_round",
        }
    }

    pub fn level(&self) -> &'static str {
        match self {
            Self::Incident { .. }
            | Self::AdmissionClosed { .. }
            | Self::StepFailed { .. }
            | Self::UnresolvedRound { .. } => "error",
            Self::KidCut { verdict } if *verdict != "proven" => "error",
            Self::RoundsDisabled { .. }
            | Self::PartitionMarginLow { .. }
            | Self::ForeignLeaf { .. }
            | Self::DrainBlocked { .. }
            | Self::AdmissionLeftOpen { .. }
            | Self::Paused { .. }
            | Self::TombstoneOverdue { .. } => "warn",
            _ => "info",
        }
    }

    /// One JSON line for stderr.
    pub fn json_line(&self) -> String {
        let mut line = format!(
            "{{\"event\":\"{}\",\"level\":\"{}\"",
            self.code(),
            self.level()
        );
        let mut field = |name: &str, value: String| {
            let _ = write!(line, ",\"{name}\":{value}");
        };
        let quoted = |text: &str| format!("\"{text}\"");
        match self {
            Self::RoundsDisabled { due_pairs } => field("due_pairs", due_pairs.to_string()),
            Self::Started { timings } => field("timings", quoted(timings)),
            Self::LeafCreated { parent, hour_us } => {
                field("parent", quoted(parent));
                field("hour_us", hour_us.to_string());
            }
            Self::PartitionMarginLow {
                parent,
                margin_minutes,
            } => {
                field("parent", quoted(parent));
                field("margin_minutes", margin_minutes.to_string());
            }
            Self::ForeignLeaf { parent, oid } => {
                field("parent", quoted(parent));
                field("oid", oid.to_string());
            }
            Self::RoundStep { operation_id, step } => {
                field("operation_id", quoted(&operation_id.to_string()));
                field("step", quoted(step));
            }
            Self::DrainBlocked { operation_id }
            | Self::Paused { operation_id }
            | Self::TombstoneOverdue { operation_id }
            | Self::UnresolvedRound { operation_id } => {
                field("operation_id", quoted(&operation_id.to_string()));
            }
            Self::Incident {
                operation_id,
                reason,
                recorded,
            } => {
                field(
                    "operation_id",
                    operation_id.map_or("null".to_owned(), |id| quoted(&id.to_string())),
                );
                field("reason", quoted(reason));
                field("recorded", recorded.to_string());
            }
            Self::AdmissionClosed { reason } | Self::AdmissionLeftOpen { reason } => {
                field("reason", quoted(reason));
            }
            Self::RoundComplete {
                operation_id,
                round_ms,
                standby_ms,
            } => {
                field("operation_id", quoted(&operation_id.to_string()));
                field("round_ms", round_ms.to_string());
                field("standby_ms", standby_ms.to_string());
            }
            Self::KidCut { verdict } => field("verdict", quoted(verdict)),
            Self::StepFailed { step, sqlstate } => {
                field("step", quoted(step));
                field(
                    "sqlstate",
                    sqlstate.as_deref().map_or("null".to_owned(), quoted),
                );
            }
        }
        line.push('}');
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_disabled_is_closed_warn_json() {
        let event = LifecycleEvent::RoundsDisabled { due_pairs: 3 };
        assert_eq!(
            event.json_line(),
            "{\"event\":\"journal_lifecycle_rounds_disabled\",\"level\":\"warn\",\"due_pairs\":3}"
        );
    }

    #[test]
    fn json_lines_carry_only_codes_and_numbers() {
        let event = LifecycleEvent::Incident {
            operation_id: None,
            reason: "drain_unknown",
            recorded: false,
        };
        assert_eq!(
            event.json_line(),
            "{\"event\":\"journal_lifecycle_incident\",\"level\":\"error\",\"operation_id\":null,\"reason\":\"drain_unknown\",\"recorded\":false}"
        );
        let step = LifecycleEvent::StepFailed {
            step: "capture",
            sqlstate: Some("MR001".into()),
        };
        assert!(step.json_line().ends_with("\"sqlstate\":\"MR001\"}"));
        assert_eq!(LifecycleEvent::KidCut { verdict: "proven" }.level(), "info");
        assert_eq!(
            LifecycleEvent::KidCut { verdict: "unknown" }.level(),
            "error"
        );
    }
}

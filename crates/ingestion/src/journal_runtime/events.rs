use super::{Sink, TaskEvent, emit};

/// Events of the runtime itself, around the tasks it drives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeEvent {
    NotLeader {
        task: &'static str,
        seconds: u64,
    },
    StepFailed {
        task: &'static str,
        step: &'static str,
        sqlstate: Option<String>,
    },
    Stopping,
    CloseTimedOut,
    ConnectionReleaseTimedOut,
}

impl RuntimeEvent {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotLeader { .. } => "journal_runtime_not_leader",
            Self::StepFailed { .. } => "journal_runtime_step_failed",
            Self::Stopping => "journal_runtime_stopping",
            Self::CloseTimedOut => "journal_runtime_sessions_forced_closed",
            Self::ConnectionReleaseTimedOut => "journal_runtime_connection_forced_closed",
        }
    }

    pub fn level(&self) -> &'static str {
        match self {
            Self::NotLeader { .. } | Self::CloseTimedOut | Self::ConnectionReleaseTimedOut => {
                "warn"
            }
            Self::StepFailed { .. } => "error",
            Self::Stopping => "info",
        }
    }

    /// Writes the event through `tracing` at its [`level`](Self::level)
    /// (4-08 S6): its catalog message, the code in `code` and the static
    /// fields under `journal_runtime_` names. A SQLSTATE of another shape
    /// (driver text) is left out.
    pub fn log(&self) {
        let code = self.code();
        match self {
            Self::NotLeader { task, seconds } => {
                tracing::warn!(
                    code,
                    journal_runtime_task = *task,
                    journal_runtime_seconds = *seconds,
                    "journal task is not the leader"
                );
            }
            Self::StepFailed {
                task,
                step,
                sqlstate,
            } => {
                let sqlstate = sqlstate.as_deref().filter(|state| is_sqlstate(state));
                tracing::error!(
                    code,
                    journal_runtime_task = *task,
                    journal_runtime_step = *step,
                    sqlstate,
                    "journal task step failed"
                );
            }
            Self::Stopping => tracing::info!(code, "journal maintenance stopping"),
            Self::CloseTimedOut => tracing::warn!(code, "journal task sessions forced closed"),
            Self::ConnectionReleaseTimedOut => {
                tracing::warn!(code, "journal task connection forced closed");
            }
        }
    }

    pub(super) fn emit(self, sink: &Sink) {
        emit(sink, TaskEvent::Runtime(&self));
    }
}

fn is_sqlstate(state: &str) -> bool {
    state.len() == 5
        && state
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::RuntimeEvent;
    use crate::test_log::{keys, logged};
    use metrilark_core::telemetry::catalog;
    use serde_json::json;

    #[test]
    fn forced_session_closure_has_a_warning_event() {
        for event in [
            RuntimeEvent::CloseTimedOut,
            RuntimeEvent::ConnectionReleaseTimedOut,
        ] {
            let (lines, _) = logged(|| event.log());
            assert_eq!(lines[0]["level"], "WARN");
            assert!(
                lines[0]["code"]
                    .as_str()
                    .expect("code")
                    .ends_with("forced_closed")
            );
            assert_eq!(keys(&lines[0]), ["code", "message"]);
        }
    }

    #[test]
    fn closed_runtime_json_has_no_driver_text() {
        for state in [
            None,
            Some("driver error\nsecret".into()),
            Some("mr001".into()),
            Some("MR001".into()),
        ] {
            let event = RuntimeEvent::StepFailed {
                task: "journal_lifecycle",
                step: "meta",
                sqlstate: state.clone(),
            };
            let (lines, text) = logged(|| event.log());
            assert!(!text.contains("secret"), "{text}");
            let line = &lines[0];
            assert_eq!(
                (
                    &line["level"],
                    &line["journal_runtime_task"],
                    &line["journal_runtime_step"]
                ),
                (&json!("ERROR"), &json!("journal_lifecycle"), &json!("meta"))
            );
            if state.as_deref() == Some("MR001") {
                assert_eq!(line["sqlstate"], "MR001");
                assert_eq!(keys(line).len(), 5, "{line}");
            } else {
                assert!(line.get("sqlstate").is_none(), "{line}");
                assert_eq!(keys(line).len(), 4, "{line}");
            }
        }
        let event = RuntimeEvent::NotLeader {
            task: "journal_cleanup",
            seconds: 300,
        };
        let (lines, _) = logged(|| event.log());
        assert_eq!(
            keys(&lines[0]),
            [
                "code",
                "journal_runtime_seconds",
                "journal_runtime_task",
                "message"
            ]
        );
        assert_eq!(lines[0]["journal_runtime_seconds"], 300);
    }

    #[test]
    fn every_event_is_a_catalog_message_with_its_code_and_level() {
        let events = [
            RuntimeEvent::NotLeader {
                task: "journal_cleanup",
                seconds: 300,
            },
            RuntimeEvent::StepFailed {
                task: "journal_cleanup",
                step: "acquire",
                sqlstate: None,
            },
            RuntimeEvent::Stopping,
            RuntimeEvent::CloseTimedOut,
            RuntimeEvent::ConnectionReleaseTimedOut,
        ];
        let (lines, text) = logged(|| events.iter().for_each(RuntimeEvent::log));
        assert_eq!(lines.len(), events.len(), "{text}");
        assert!(!text.contains("[redacted]"), "{text}");
        for (event, line) in events.iter().zip(&lines) {
            assert!(
                catalog::approved(line["message"].as_str().expect("message")),
                "{line}"
            );
            assert_eq!(line["code"], event.code());
            assert_eq!(line["level"], event.level().to_ascii_uppercase());
            assert_eq!(
                line["target"],
                "metrilark_ingestion::journal_runtime::events"
            );
        }
        assert_eq!(keys(&lines[2]), ["code", "message"]);
    }
}

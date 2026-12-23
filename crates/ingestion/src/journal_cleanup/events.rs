use chrono::{DateTime, Utc};

/// Signals for 4-08. This module does not alert and does not resume a pause.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CleanupEvent {
    /// `maint_paused_at` is older than 6 hours and not yet 24.
    PauseAged { age_seconds: i64 },
    /// `maint_paused_at` is older than 24 hours.
    PausePage { age_seconds: i64 },
    /// A forward event hour was created. Pause does not suppress this.
    ForwardPartition { hour: DateTime<Utc> },
    /// The oldest hour was dropped. `replay` means the 8 GiB path, not 72 h.
    Dropped { hour: DateTime<Utc>, replay: bool },
    /// A destructive step was refused. The rows stay.
    Denied { reason: String },
}

impl CleanupEvent {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::PauseAged { .. } => "journal_cleanup_pause_aged",
            Self::PausePage { .. } => "journal_cleanup_pause_page",
            Self::ForwardPartition { .. } => "journal_cleanup_forward_partition",
            Self::Dropped { .. } => "journal_cleanup_dropped",
            Self::Denied { .. } => "journal_cleanup_denied",
        }
    }

    pub const fn level(&self) -> &'static str {
        match self {
            Self::PausePage { .. } => "error",
            Self::PauseAged { .. } | Self::Denied { .. } | Self::Dropped { replay: true, .. } => {
                "warn"
            }
            _ => "info",
        }
    }

    /// Writes the event through `tracing` at its [`level`](Self::level)
    /// (4-08 S6): its catalog message, the code in `code` and the static
    /// fields under `cleanup_` names.
    pub fn log(&self) {
        let code = self.code();
        match self {
            Self::PauseAged { age_seconds } => {
                tracing::warn!(
                    code,
                    cleanup_age_seconds = *age_seconds,
                    "journal cleanup pause is aged"
                );
            }
            Self::PausePage { age_seconds } => {
                tracing::error!(
                    code,
                    cleanup_age_seconds = *age_seconds,
                    "journal cleanup pause needs an operator"
                );
            }
            Self::ForwardPartition { hour } => {
                tracing::info!(
                    code,
                    cleanup_hour_us = hour.timestamp_micros(),
                    "journal cleanup created a forward partition"
                );
            }
            Self::Dropped { hour, replay: true } => {
                tracing::warn!(
                    code,
                    cleanup_hour_us = hour.timestamp_micros(),
                    cleanup_replay = true,
                    "journal cleanup dropped the oldest hour"
                );
            }
            Self::Dropped {
                hour,
                replay: false,
            } => {
                tracing::info!(
                    code,
                    cleanup_hour_us = hour.timestamp_micros(),
                    cleanup_replay = false,
                    "journal cleanup dropped the oldest hour"
                );
            }
            Self::Denied { reason } => {
                tracing::warn!(
                    code,
                    reason = reason_code(reason),
                    "journal cleanup refused a destructive step"
                );
            }
        }
    }
}

fn reason_code(reason: &str) -> &str {
    if !reason.is_empty()
        && reason.len() <= 48
        && reason
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        reason
    } else {
        "unknown"
    }
}

#[cfg(test)]
mod tests {
    use super::CleanupEvent;
    use crate::test_log::{keys, logged};
    use chrono::DateTime;
    use metrilark_core::telemetry::catalog;
    use serde_json::json;

    #[test]
    fn outputs_are_closed() {
        for reason in ["", "injected\"\n", "UPPER", "кириллица", &"x".repeat(49)] {
            let event = CleanupEvent::Denied {
                reason: reason.into(),
            };
            let (lines, _) = logged(|| event.log());
            assert_eq!(keys(&lines[0]), ["code", "message", "reason"]);
            assert_eq!(
                (&lines[0]["code"], &lines[0]["level"], &lines[0]["reason"]),
                (
                    &json!("journal_cleanup_denied"),
                    &json!("WARN"),
                    &json!("unknown")
                )
            );
        }
        let longest = "x".repeat(48);
        for reason in ["ok_123", longest.as_str()] {
            let event = CleanupEvent::Denied {
                reason: reason.into(),
            };
            let (lines, _) = logged(|| event.log());
            assert_eq!(lines[0]["reason"], reason);
        }
        let hour = DateTime::from_timestamp(3600, 0).expect("hour");
        let events = [
            CleanupEvent::PauseAged { age_seconds: 7 },
            CleanupEvent::PausePage { age_seconds: 8 },
            CleanupEvent::ForwardPartition { hour },
            CleanupEvent::Dropped {
                hour,
                replay: false,
            },
            CleanupEvent::Dropped { hour, replay: true },
        ];
        let (lines, text) = logged(|| events.iter().for_each(CleanupEvent::log));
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
                "metrilark_ingestion::journal_cleanup::events"
            );
        }
        assert_eq!(lines[0]["cleanup_age_seconds"], 7);
        assert_eq!(lines[1]["cleanup_age_seconds"], 8);
        assert_eq!(keys(&lines[1]), ["cleanup_age_seconds", "code", "message"]);
        assert_eq!(lines[2]["cleanup_hour_us"], 3_600_000_000_i64);
        assert_eq!(keys(&lines[2]), ["cleanup_hour_us", "code", "message"]);
        for (line, replay) in [(&lines[3], false), (&lines[4], true)] {
            assert_eq!(
                keys(line),
                ["cleanup_hour_us", "cleanup_replay", "code", "message"]
            );
            assert_eq!(
                (&line["cleanup_hour_us"], &line["cleanup_replay"]),
                (&json!(3_600_000_000_i64), &json!(replay))
            );
        }
    }
}

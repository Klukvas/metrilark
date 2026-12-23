//! Closed guard events. They carry static codes, numbers and LSNs only: no
//! event data, SQL text, driver messages or connection values. The binary
//! writes each one through `tracing` with a catalog message (4-08 S5).
use super::timings::GuardTimings;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuardEvent {
    Started {
        timings: GuardTimings,
    },
    /// `journal.allow_degraded` as read once per start: on, off or invalid
    /// (missing or any other value; fails closed, reported as an error).
    AllowDegraded {
        value: &'static str,
    },
    Reconciled {
        decision: &'static str,
    },
    /// Passive on a standby: nothing is changed or written.
    StandbyNode,
    PrimaryNode,
    Degraded {
        cause: &'static str,
        from_lsn: Option<u64>,
    },
    /// Entry condition holds but `journal.allow_degraded` forbids it.
    DegradeForbidden {
        cause: &'static str,
    },
    /// Start-up found an unlogged empty parameter with degradation forbidden.
    RestoredSynchronous,
    ReturnStarted,
    ReturnLsn {
        to_lsn: u64,
    },
    ReturnAborted {
        cause: &'static str,
    },
    Synchronous {
        to_lsn: u64,
        caught_up_lsn: u64,
    },
    Terminated {
        pid: i32,
        role: &'static str,
    },
    RetentionDeleted {
        rows: u64,
    },
    StepFailed {
        step: &'static str,
        sqlstate: Option<String>,
    },
    Stopping {
        signal: &'static str,
    },
    /// Fatal refusal of the process: its static exit code (non-zero exit).
    Exit {
        code: &'static str,
    },
}

impl GuardEvent {
    pub fn level(&self) -> &'static str {
        match self {
            Self::AllowDegraded { value } if *value != "on" && *value != "off" => "error",
            Self::DegradeForbidden { .. }
            | Self::RestoredSynchronous
            | Self::StepFailed { .. }
            | Self::Exit { .. } => "error",
            Self::Degraded { .. } | Self::ReturnAborted { .. } | Self::Terminated { .. } => "warn",
            _ => "info",
        }
    }

    pub const fn code(&self) -> &'static str {
        match self {
            Self::Started { .. } => "journal_guard_started",
            Self::AllowDegraded { .. } => "journal_guard_allow_degraded",
            Self::Reconciled { .. } => "journal_guard_reconciled",
            Self::StandbyNode => "journal_guard_standby_node",
            Self::PrimaryNode => "journal_guard_primary_node",
            Self::Degraded { .. } => "journal_guard_degraded",
            Self::DegradeForbidden { .. } => "journal_guard_degrade_forbidden",
            Self::RestoredSynchronous => "journal_guard_restored_synchronous",
            Self::ReturnStarted => "journal_guard_return_started",
            Self::ReturnLsn { .. } => "journal_guard_return_lsn",
            Self::ReturnAborted { .. } => "journal_guard_return_aborted",
            Self::Synchronous { .. } => "journal_guard_synchronous",
            Self::Terminated { .. } => "journal_guard_terminated",
            Self::RetentionDeleted { .. } => "journal_guard_retention_deleted",
            Self::StepFailed { .. } => "journal_guard_step_failed",
            Self::Stopping { .. } => "journal_guard_stopping",
            Self::Exit { .. } => "journal_guard_exit",
        }
    }
}

/// 64-bit WAL position as PostgreSQL `pg_lsn` text (`X/Y`, hexadecimal).
pub fn format_lsn(value: u64) -> String {
    format!("{:X}/{:X}", value >> 32, value & 0xFFFF_FFFF)
}

/// A SQLSTATE code: five digits or uppercase letters, never driver text.
pub fn is_sqlstate(value: &str) -> bool {
    value.len() == 5
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::{GuardEvent, format_lsn, is_sqlstate};

    #[test]
    fn lsn_text_and_levels_are_fixed() {
        assert_eq!(format_lsn(0x0300_0060), "0/3000060");
        assert_eq!(format_lsn((1 << 32) | 0xA), "1/A");
        assert_eq!(
            GuardEvent::AllowDegraded { value: "invalid" }.level(),
            "error"
        );
        assert_eq!(GuardEvent::AllowDegraded { value: "off" }.level(), "info");
        let degraded = GuardEvent::Degraded {
            cause: "no_sync_standby",
            from_lsn: None,
        };
        assert_eq!(
            (degraded.level(), degraded.code()),
            ("warn", "journal_guard_degraded")
        );
    }

    #[test]
    fn only_a_sqlstate_shape_is_a_sqlstate() {
        assert!(is_sqlstate("57P01"));
        for text in ["password=secret", "57p01", "5701", "57P011", ""] {
            assert!(!is_sqlstate(text), "{text}");
        }
    }
}

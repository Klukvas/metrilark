//! Start-up reconciliation (ADR-0001 §3 «Рестарт guard»): the effective
//! `synchronous_standby_names` against the last `durability_log` row.
use std::time::Duration;

/// The only value of the synchronous mode.
pub const STANDBY_NAMES: &str = "journal_standby";

/// Last row of `durability_log` (by `at`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastRow {
    None,
    Synchronous,
    /// Degraded since `age` by the primary clock (negative ages count as 0).
    Degraded {
        age: Duration,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reconcile {
    /// `'journal_standby'` and the last row synchronous or no rows.
    Synchronous,
    /// `''` and the last row degraded: continue, 5 min counted from its `at`.
    ContinueDegraded { age: Duration },
    /// `''` without a degraded row and `allow_degraded = on`: append the
    /// missing degraded row with an unknown (NULL) `from_lsn`.
    RecordUnloggedDegrade,
    /// `''` without a degraded row and `allow_degraded = off`: restore
    /// `'journal_standby'`, reload and report the error.
    RestoreSynchronous,
    /// `'journal_standby'` and the last row degraded: finish the return
    /// (ALTER/reload again, then `to_lsn`, standby flush, synchronous row).
    FinishReturn { age: Duration },
    /// Any other value: change nothing and exit with an error.
    UnknownParameter,
}

pub fn reconcile(parameter: &str, last: LastRow, allow_degraded: bool) -> Reconcile {
    match (parameter, last) {
        (STANDBY_NAMES, LastRow::None | LastRow::Synchronous) => Reconcile::Synchronous,
        (STANDBY_NAMES, LastRow::Degraded { age }) => Reconcile::FinishReturn { age },
        ("", LastRow::Degraded { age }) => Reconcile::ContinueDegraded { age },
        ("", LastRow::None | LastRow::Synchronous) if allow_degraded => {
            Reconcile::RecordUnloggedDegrade
        }
        ("", LastRow::None | LastRow::Synchronous) => Reconcile::RestoreSynchronous,
        _ => Reconcile::UnknownParameter,
    }
}

impl Reconcile {
    /// The value written again (ALTER SYSTEM + reload, idempotent) by every
    /// reconciliation, so `postgresql.auto.conf` always equals the effective
    /// value: a crash between ALTER and reload leaves no divergent file.
    pub const fn parameter(self) -> Option<&'static str> {
        match self {
            Self::Synchronous | Self::RestoreSynchronous | Self::FinishReturn { .. } => {
                Some(STANDBY_NAMES)
            }
            Self::ContinueDegraded { .. } | Self::RecordUnloggedDegrade => Some(""),
            Self::UnknownParameter => None,
        }
    }

    pub const fn code(self) -> &'static str {
        match self {
            Self::Synchronous => "synchronous",
            Self::ContinueDegraded { .. } => "continue_degraded",
            Self::RecordUnloggedDegrade => "record_unlogged_degrade",
            Self::RestoreSynchronous => "restore_synchronous",
            Self::FinishReturn { .. } => "finish_return",
            Self::UnknownParameter => "unknown_parameter",
        }
    }
}

/// `journal.allow_degraded` as read once per guard start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllowDegraded {
    On,
    Off,
    /// Missing or not a PostgreSQL boolean spelling: fails closed.
    Invalid,
}

impl AllowDegraded {
    /// PostgreSQL boolean spellings, case-insensitive: on/off, true/false,
    /// yes/no, 1/0. Missing, prefixes, padding or anything else: invalid.
    pub fn parse(value: Option<&str>) -> Self {
        let Some(value) = value else {
            return Self::Invalid;
        };
        match value.to_ascii_lowercase().as_str() {
            "on" | "true" | "yes" | "1" => Self::On,
            "off" | "false" | "no" | "0" => Self::Off,
            _ => Self::Invalid,
        }
    }

    /// Only an explicit `on` permits degradation.
    pub const fn permits(self) -> bool {
        matches!(self, Self::On)
    }

    pub const fn code(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Invalid => "invalid",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AllowDegraded, LastRow, Reconcile, reconcile};
    use std::time::Duration;

    #[test]
    fn every_start_up_combination_of_parameter_and_last_row() {
        let age = Duration::from_secs(42);
        let degraded = LastRow::Degraded { age };
        let cases = [
            (
                "journal_standby",
                LastRow::None,
                true,
                Reconcile::Synchronous,
            ),
            (
                "journal_standby",
                LastRow::Synchronous,
                false,
                Reconcile::Synchronous,
            ),
            (
                "journal_standby",
                degraded,
                true,
                Reconcile::FinishReturn { age },
            ),
            (
                "journal_standby",
                degraded,
                false,
                Reconcile::FinishReturn { age },
            ),
            ("", degraded, true, Reconcile::ContinueDegraded { age }),
            ("", degraded, false, Reconcile::ContinueDegraded { age }),
            (
                "",
                LastRow::Synchronous,
                true,
                Reconcile::RecordUnloggedDegrade,
            ),
            ("", LastRow::None, true, Reconcile::RecordUnloggedDegrade),
            (
                "",
                LastRow::Synchronous,
                false,
                Reconcile::RestoreSynchronous,
            ),
            ("", LastRow::None, false, Reconcile::RestoreSynchronous),
            (
                "FIRST 1 (journal_standby)",
                LastRow::Synchronous,
                true,
                Reconcile::UnknownParameter,
            ),
            ("*", degraded, true, Reconcile::UnknownParameter),
            (
                "journal_standby ",
                LastRow::None,
                true,
                Reconcile::UnknownParameter,
            ),
        ];
        for (parameter, last, allow, expected) in cases {
            assert_eq!(
                reconcile(parameter, last, allow),
                expected,
                "{parameter:?} {last:?} {allow}"
            );
        }
    }

    #[test]
    fn every_reconciliation_rewrites_the_decided_parameter() {
        let age = Duration::from_secs(1);
        for (decision, value) in [
            (Reconcile::Synchronous, Some("journal_standby")),
            (Reconcile::RestoreSynchronous, Some("journal_standby")),
            (Reconcile::FinishReturn { age }, Some("journal_standby")),
            (Reconcile::ContinueDegraded { age }, Some("")),
            (Reconcile::RecordUnloggedDegrade, Some("")),
            (Reconcile::UnknownParameter, None),
        ] {
            assert_eq!(decision.parameter(), value, "{decision:?}");
        }
    }

    #[test]
    fn allow_degraded_accepts_postgres_boolean_spellings_only() {
        for on in ["on", "ON", "true", "True", "yes", "YES", "1"] {
            assert_eq!(AllowDegraded::parse(Some(on)), AllowDegraded::On, "{on}");
        }
        for off in ["off", "Off", "false", "FALSE", "no", "No", "0"] {
            assert_eq!(AllowDegraded::parse(Some(off)), AllowDegraded::Off, "{off}");
        }
        assert!(AllowDegraded::On.permits());
        assert!(!AllowDegraded::Off.permits());
        for invalid in [
            None,
            Some(""),
            Some("t"),
            Some("y"),
            Some("of"),
            Some("2"),
            Some("on "),
            Some(" off"),
            Some("enabled"),
        ] {
            let flag = AllowDegraded::parse(invalid);
            assert_eq!(flag, AllowDegraded::Invalid, "{invalid:?}");
            assert!(!flag.permits(), "fails closed: {invalid:?}");
        }
    }
}

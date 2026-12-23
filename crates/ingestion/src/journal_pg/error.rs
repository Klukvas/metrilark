//! Closed engine error taxonomy and its 503 disposition for the 2-02 adapter.
//!
//! Errors never carry driver text, SQL or submitted values: only the phase,
//! a stable cause and, for diagnostics, the five-character SQLSTATE.
use sqlx::Error;

/// Where the transaction was when it failed; decides what persisted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// Before BEGIN was sent (connection acquisition included).
    Connect,
    /// BEGIN .. last statement before COMMIT: nothing can be committed.
    Transaction,
    /// COMMIT was sent: the outcome is unknown until a reply arrives.
    Commit,
    /// After a successful COMMIT: the durability barrier (with or without inserts).
    Barrier,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EngineError {
    #[error("invalid_request:{0}")]
    InvalidRequest(&'static str),
    #[error("invalid_plan:{0}")]
    InvalidPlan(&'static str),
    #[error("begin_deadline")]
    BeginDeadline,
    #[error("pool_exhausted")]
    PoolExhausted,
    /// `lock_timeout` (2 s) inside `journal.lock_keys`: a key race.
    #[error("key_lock_timeout")]
    KeyLockTimeout { business_keys: bool },
    /// `lock_timeout` on any later statement (partition DDL ATTACH/DETACH).
    #[error("ddl_lock_timeout")]
    DdlLockTimeout,
    /// Server role timeout (statement/transaction/idle) before COMMIT.
    #[error("role_timeout")]
    RoleTimeout { sqlstate: &'static str },
    /// Client bound of the active SQL transaction (8 s) before COMMIT.
    #[error("transaction_deadline")]
    TransactionDeadline,
    /// ACK bound (25 s from the body) reached; COMMIT outcome per persistence.
    #[error("ack_deadline")]
    AckDeadline { persistence: Persistence },
    /// EOF/connection failure or error while COMMIT was in flight.
    #[error("commit_unknown")]
    CommitUnknown,
    /// EOF/connection failure before COMMIT was sent: nothing persisted.
    #[error("connection_lost")]
    ConnectionLost,
    #[error("partition_missing")]
    PartitionMissing,
    /// `journal_meta` absent, pending or not the expected origin.
    #[error("admission_closed")]
    AdmissionClosed,
    /// An active transaction observed a different epoch from the pinned origin.
    #[error("epoch_changed")]
    EpochChanged { actual: i32 },
    /// Session settings differ from the ingest_writer contract.
    #[error("session_invariant:{0}")]
    SessionInvariant(&'static str),
    #[error("crash_recovery")]
    CrashRecovery,
    #[error("no_primary")]
    NoPrimary,
    /// Any other server or driver refusal before COMMIT.
    #[error("journal_unavailable")]
    JournalUnavailable { sqlstate: Option<String> },
    /// The standby flush LSN did not reach the sample within the barrier
    /// bound. With inserts the rows are committed without ACK.
    #[error("lsn_barrier")]
    LsnBarrier { persistence: Persistence },
    /// No synchronous streaming standby: NULL flush LSN closes the response.
    #[error("standby_lsn_unavailable")]
    StandbyLsnUnavailable { persistence: Persistence },
    /// Driver or server failure during the barrier after a COMMIT with
    /// inserts: the rows exist, nothing is acknowledged.
    #[error("barrier_failed")]
    BarrierFailed { sqlstate: Option<String> },
}

/// Outcome of the journal write as far as the engine can know it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Persistence {
    NotWritten,
    Unknown,
    CommittedWithoutAck,
}

/// `Retry-After` class of ADR-0002 §10 (2-25): 1 s, 5 s ± 20 %, 15 s ± 20 %.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryClass {
    Race,
    Transient,
    Capacity,
}

impl RetryClass {
    pub const fn base_seconds(self) -> u16 {
        match self {
            Self::Race => 1,
            Self::Transient => 5,
            Self::Capacity => 15,
        }
    }
}

/// Names equal the 2-02 preparation `UnavailableReason` variants one to one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    EventIdRace,
    BusinessKeyRace,
    LsnBarrier,
    InvalidWriteInput,
    BeginDeadline,
    PoolExhausted,
    RoleTimeout,
    DdlLockTimeout,
    AckDeadline,
    CommitUnknown,
    ReplicaWait,
    CrashRecovery,
    NoPrimary,
    DedupKeyStore,
    /// ingest_writer session settings differ from the role contract (`row_security` etc.).
    SessionInvariant,
    PartitionMissing,
    AdmissionClosed,
}

impl Reason {
    pub const fn class(self) -> RetryClass {
        match self {
            Self::EventIdRace | Self::BusinessKeyRace | Self::LsnBarrier => RetryClass::Race,
            Self::PartitionMissing | Self::AdmissionClosed => RetryClass::Capacity,
            Self::InvalidWriteInput
            | Self::BeginDeadline
            | Self::PoolExhausted
            | Self::RoleTimeout
            | Self::DdlLockTimeout
            | Self::AckDeadline
            | Self::CommitUnknown
            | Self::ReplicaWait
            | Self::CrashRecovery
            | Self::NoPrimary
            | Self::DedupKeyStore
            | Self::SessionInvariant => RetryClass::Transient,
        }
    }
}

/// Every engine error is a 503 with a fixed cause and persistence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Disposition {
    pub reason: Reason,
    pub persistence: Persistence,
}

impl EngineError {
    pub fn disposition(&self) -> Disposition {
        let (reason, persistence) = match self {
            Self::InvalidRequest(_) | Self::InvalidPlan(_) => {
                (Reason::InvalidWriteInput, Persistence::NotWritten)
            }
            Self::BeginDeadline => (Reason::BeginDeadline, Persistence::NotWritten),
            Self::PoolExhausted => (Reason::PoolExhausted, Persistence::NotWritten),
            Self::KeyLockTimeout {
                business_keys: false,
            } => (Reason::EventIdRace, Persistence::NotWritten),
            Self::KeyLockTimeout {
                business_keys: true,
            } => (Reason::BusinessKeyRace, Persistence::NotWritten),
            Self::DdlLockTimeout => (Reason::DdlLockTimeout, Persistence::NotWritten),
            Self::RoleTimeout { .. } | Self::TransactionDeadline => {
                (Reason::RoleTimeout, Persistence::NotWritten)
            }
            Self::AckDeadline { persistence } => (Reason::AckDeadline, *persistence),
            Self::CommitUnknown => (Reason::CommitUnknown, Persistence::Unknown),
            Self::ConnectionLost => (Reason::CommitUnknown, Persistence::NotWritten),
            Self::PartitionMissing => (Reason::PartitionMissing, Persistence::NotWritten),
            Self::AdmissionClosed | Self::EpochChanged { .. } => {
                (Reason::AdmissionClosed, Persistence::NotWritten)
            }
            Self::SessionInvariant(_) => (Reason::SessionInvariant, Persistence::NotWritten),
            Self::JournalUnavailable { .. } => (Reason::DedupKeyStore, Persistence::NotWritten),
            Self::CrashRecovery => (Reason::CrashRecovery, Persistence::NotWritten),
            Self::NoPrimary => (Reason::NoPrimary, Persistence::NotWritten),
            Self::LsnBarrier { persistence } => (Reason::LsnBarrier, *persistence),
            Self::StandbyLsnUnavailable { persistence } => (Reason::ReplicaWait, *persistence),
            Self::BarrierFailed { .. } => (Reason::ReplicaWait, Persistence::CommittedWithoutAck),
        };
        Disposition {
            reason,
            persistence,
        }
    }

    /// Connect-phase classification. A pool acquisition timeout is
    /// [`Self::PoolExhausted`], the 503 transient class.
    pub fn classify_connect(error: &Error) -> Self {
        Self::from_sqlx(error, Phase::Connect, Step::Other)
    }

    /// Classifies a driver error of one phase without keeping its text.
    pub(crate) fn from_sqlx(error: &Error, phase: Phase, step: Step) -> Self {
        if phase == Phase::Commit {
            // Whatever COMMIT reported or however the connection ended, only an
            // explicit success proves the outcome; never guess "not written".
            return Self::CommitUnknown;
        }
        let Some(database) = error.as_database_error() else {
            return match (error, phase) {
                (Error::PoolTimedOut, _) => Self::PoolExhausted,
                (_, Phase::Connect) => Self::JournalUnavailable { sqlstate: None },
                _ => Self::ConnectionLost,
            };
        };
        let sqlstate = database
            .code()
            .map(|code| code.into_owned())
            .unwrap_or_default();
        let constraint = database.constraint().is_some();
        classify_sqlstate(&sqlstate, constraint, step)
    }
}

/// Which statement failed; needed to tell a key race from a DDL lock wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Other,
    LockKeys {
        business_keys: bool,
    },
    /// INSERT into dedup_event_key / dedup_business_key.
    InsertKeys,
    InsertRecords,
}

fn classify_sqlstate(sqlstate: &str, constraint: bool, step: Step) -> EngineError {
    match (sqlstate, step) {
        ("55P03", Step::LockKeys { business_keys }) => {
            EngineError::KeyLockTimeout { business_keys }
        }
        ("55P03", _) => EngineError::DdlLockTimeout,
        ("57014", _) => EngineError::RoleTimeout { sqlstate: "57014" },
        ("25P03", _) => EngineError::RoleTimeout { sqlstate: "25P03" },
        ("25P04", _) => EngineError::RoleTimeout { sqlstate: "25P04" },
        // "no partition of relation found for row" has no constraint name; it
        // applies to journal.event and to both keytables (ADR-0001 §5).
        ("23514", Step::InsertKeys | Step::InsertRecords) if !constraint => {
            EngineError::PartitionMissing
        }
        ("23514" | "23502" | "22001" | "22003" | "22P02", _) => {
            EngineError::InvalidPlan("row rejected by journal constraints")
        }
        ("57P03", _) => EngineError::CrashRecovery,
        ("25006", _) => EngineError::NoPrimary,
        _ => EngineError::JournalUnavailable {
            sqlstate: Some(sqlstate.to_owned()),
        },
    }
}

/// Result of a write that did not reach ACK: an engine 503 or the resolver's refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteFailure<E> {
    Engine(EngineError),
    /// The resolver refused under locks; the transaction was rolled back.
    Refused(E),
}

impl<E> From<EngineError> for WriteFailure<E> {
    fn from(error: EngineError) -> Self {
        Self::Engine(error)
    }
}

#[cfg(test)]
mod tests {
    use super::{EngineError, Persistence, Reason, RetryClass, Step, classify_sqlstate};
    use sqlx::Error;

    #[test]
    fn retry_classes_match_the_2_25_table() {
        assert_eq!(RetryClass::Race.base_seconds(), 1);
        assert_eq!(RetryClass::Transient.base_seconds(), 5);
        assert_eq!(RetryClass::Capacity.base_seconds(), 15);
        for reason in [
            Reason::EventIdRace,
            Reason::BusinessKeyRace,
            Reason::LsnBarrier,
        ] {
            assert_eq!(reason.class(), RetryClass::Race, "{reason:?}");
        }
        for reason in [Reason::PartitionMissing, Reason::AdmissionClosed] {
            assert_eq!(reason.class(), RetryClass::Capacity, "{reason:?}");
        }
        for reason in [
            Reason::BeginDeadline,
            Reason::AckDeadline,
            Reason::CommitUnknown,
            Reason::RoleTimeout,
            Reason::DdlLockTimeout,
            Reason::ReplicaWait,
            Reason::PoolExhausted,
            Reason::InvalidWriteInput,
            Reason::DedupKeyStore,
            Reason::SessionInvariant,
        ] {
            assert_eq!(reason.class(), RetryClass::Transient, "{reason:?}");
        }
    }

    #[test]
    fn session_invariant_is_distinct_from_dedup_key_store() {
        let error = EngineError::SessionInvariant("row_security");
        assert_eq!(error.to_string(), "session_invariant:row_security");
        assert_eq!(error.disposition().reason, Reason::SessionInvariant);
        assert_ne!(
            EngineError::JournalUnavailable { sqlstate: None }
                .disposition()
                .reason,
            Reason::SessionInvariant
        );
    }

    #[test]
    fn lock_timeout_inside_lock_keys_is_a_one_second_race() {
        let error = classify_sqlstate(
            "55P03",
            false,
            Step::LockKeys {
                business_keys: false,
            },
        );
        assert_eq!(
            error,
            EngineError::KeyLockTimeout {
                business_keys: false
            }
        );
        let disposition = error.disposition();
        assert_eq!(
            (disposition.reason, disposition.persistence),
            (Reason::EventIdRace, Persistence::NotWritten)
        );
        assert_eq!(disposition.reason.class().base_seconds(), 1);
        let business = classify_sqlstate(
            "55P03",
            false,
            Step::LockKeys {
                business_keys: true,
            },
        )
        .disposition();
        assert_eq!(business.reason, Reason::BusinessKeyRace);
        assert_eq!(
            classify_sqlstate("55P03", false, Step::InsertRecords),
            EngineError::DdlLockTimeout
        );
    }

    #[test]
    fn commit_phase_is_never_reported_as_not_written() {
        let error = EngineError::from_sqlx(&Error::PoolClosed, super::Phase::Commit, Step::Other);
        assert_eq!(error.disposition().persistence, Persistence::Unknown);
        assert_eq!(error.disposition().reason, Reason::CommitUnknown);
        let late = EngineError::AckDeadline {
            persistence: Persistence::Unknown,
        }
        .disposition();
        assert_eq!(
            (late.reason, late.persistence),
            (Reason::AckDeadline, Persistence::Unknown)
        );
    }

    #[test]
    fn timeouts_partitions_and_barrier_map_to_fixed_causes() {
        for state in ["57014", "25P03", "25P04"] {
            assert_eq!(
                classify_sqlstate(state, false, Step::Other)
                    .disposition()
                    .reason,
                Reason::RoleTimeout
            );
        }
        assert_eq!(
            classify_sqlstate("23514", false, Step::InsertRecords),
            EngineError::PartitionMissing
        );
        // A missing keytable leaf is the same 15 s cause, not invalid input.
        let keys = classify_sqlstate("23514", false, Step::InsertKeys);
        assert_eq!(keys, EngineError::PartitionMissing);
        assert_eq!(keys.disposition().reason, Reason::PartitionMissing);
        assert!(matches!(
            classify_sqlstate("23514", true, Step::InsertKeys),
            EngineError::InvalidPlan(_)
        ));
        assert!(matches!(
            classify_sqlstate("23514", false, Step::Other),
            EngineError::InvalidPlan(_)
        ));
        assert!(matches!(
            classify_sqlstate("23514", true, Step::InsertRecords),
            EngineError::InvalidPlan(_)
        ));
        let none = Persistence::NotWritten;
        let rows = Persistence::CommittedWithoutAck;
        for persistence in [none, rows] {
            let standby = EngineError::StandbyLsnUnavailable { persistence }.disposition();
            assert_eq!(
                (standby.reason, standby.persistence),
                (Reason::ReplicaWait, persistence)
            );
            let lsn = EngineError::LsnBarrier { persistence }.disposition();
            assert_eq!(
                (lsn.reason, lsn.persistence),
                (Reason::LsnBarrier, persistence)
            );
        }
        let failed = EngineError::BarrierFailed { sqlstate: None }.disposition();
        assert_eq!(
            (failed.reason, failed.persistence),
            (Reason::ReplicaWait, rows)
        );
        assert_eq!(
            EngineError::ConnectionLost.disposition().persistence,
            Persistence::NotWritten
        );
        assert_eq!(
            EngineError::TransactionDeadline.disposition().reason,
            Reason::RoleTimeout
        );
    }
}

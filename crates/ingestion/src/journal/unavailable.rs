use crate::retry::RetryClass;

/// Closed cause of a 503. The cause fixes its `Retry-After` class by the final
/// table of ADR-0002 §10 (2-25: 1 s, 5 s ± 20 %, 15 s ± 20 %); no producer
/// chooses a number. Names never carry request data.
///
/// `ALL` must list every variant: `tests` below compare the declarations in this
/// file with `ALL`, and `class` is an exhaustive `match`. (No `macro_rules!`: the
/// tracing source audit rejects it in production code.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnavailableReason {
    // 1 s, no jitter: only a lock_timeout race inside `journal.lock_keys` and the LSN barrier.
    /// Loser of an `event_id` race: `lock_timeout` 2 s inside `journal.lock_keys` (ADR-0001 §5).
    EventIdRace,
    /// Loser of a `business_key` race: same lock, other key domain.
    BusinessKeyRace,
    /// No-insert LSN barrier did not reach the replica within 2 s (ADR-0001 §7).
    LsnBarrier,
    // 5 s ± 20 %: overload, journal and replica trouble, stores and control plane.
    /// Global ceiling 600 EPS (ADR-0004 п. 5).
    GlobalCeiling,
    /// Load-shed, concurrency limit or tower timeout (ADR-0009).
    LoadShed,
    /// In-flight body budget (64 MiB) exhausted; 503 without reading the body.
    BodyBudget,
    /// No step-6 / request admission grant (quota and EPS) before 2-03 exists, or a
    /// grant smaller than the request: ADR-0002 §10, 5 s, same in HTTP and writer.
    AdmissionGrantMissing,
    /// Crash recovery of the journal PostgreSQL.
    CrashRecovery,
    /// No primary until a manual promote.
    NoPrimary,
    /// Waiting for the replica before the guard degrades (second node lost, slow
    /// replica, guard down, strict mode, network split).
    ReplicaWait,
    /// Connection pool exhausted before the guard degrades.
    PoolExhausted,
    /// BEGIN would start more than 2 s after the body completed (ADR-0001 §7).
    BeginDeadline,
    /// COMMIT returned later than 25 s after the body completed.
    AckDeadline,
    /// EOF, timeout, dropped future or unknown COMMIT outcome; connection discarded.
    CommitUnknown,
    /// `statement_timeout`, `transaction_timeout` or `idle_in_transaction_session_timeout`
    /// of the `ingest_writer` role.
    RoleTimeout,
    /// `lock_timeout` outside `journal.lock_keys` (DDL `ATTACH`/`DETACH`).
    DdlLockTimeout,
    /// Salt store down and the (timezone, analytic day) salt is not cached.
    SaltStore,
    /// Dedup-key store unreachable (journal-pg refused/auth/TLS/connections), ADR-0002 §7.
    DedupKeyStore,
    /// `ingest_writer` session settings differ from the role contract (`row_security`
    /// and the other pinned defaults); closed label of `ingest_responses_total`.
    SessionInvariant,
    /// Control plane down after the backend-key TTL (ADR-0001 §13); never served stale.
    BackendKeyTtlExpired,
    /// No plan cache at all (ADR-0004 п. 8). With a loaded cache see `PlanVersionMissing`.
    PlanCacheMissing,
    /// Stale-if-error window of a public identifier exhausted.
    StaleIfErrorPublicId,
    /// Stale-if-error window of the plan exhausted.
    StaleIfErrorPlan,
    /// Cache miss ended in a control-plane timeout.
    CacheMissTimeout,
    /// Cache miss ended in a control-plane error.
    CacheMissError,
    /// `ingest_project` snapshot does not cover primary `received_at` (timezone
    /// change race, refreshed by the next cache update).
    ProjectSnapshot,
    /// Control plane unavailable on `diagnostic_token_lookup` (token request only).
    DiagnosticLookup,
    /// Control plane unavailable on `diagnostic_token_reserve` (token request only).
    DiagnosticReserve,
    /// Shared limit of failed token lookups exhausted (ADR-0004 п. 5).
    FailedLookupLimit,
    /// Shared limit of failed public identifier lookups exhausted (ADR-0004
    /// п. 5, 2-37): only a request whose `pid` no cache answers.
    PublicIdLookupLimit,
    /// Writer input invariant violated (indexes, candidate bound to another tenant
    /// or snapshot, missing id/tag, unserialisable payload): ADR-0002 §10, 5 s.
    InvalidWriteInput,
    // 15 s ± 20 %: budgets, seeding, closed states, missing partition or plan version,
    // CP snapshot inconsistency.
    /// Journal bytes do not fit (full journal, ADR-0001 §9).
    JournalFull,
    /// Organization share of the journal (20 %).
    OrganizationJournalShare,
    /// Side pool (staging/diagnostics) exhausted.
    SideStagingPool,
    /// Organization share of the side pool exhausted.
    OrganizationSideShare,
    /// Service-wide key budget (6 GiB) exhausted.
    KeyBudget,
    /// Free space on the journal volume below 2 GiB.
    VolumeLow,
    /// Budget snapshot older than 30 s (its coverage window has ended).
    BudgetSnapshotStale,
    /// No budget snapshot covers `received_at` yet (initial state).
    BudgetSnapshotMissing,
    /// No snapshot until exact seeding after journal-pg recreation, promote or epoch change.
    SeedPending,
    /// Journal horizon stalled > 60 s, organizations near their quota stop point.
    HorizonStalledQuotaStop,
    /// Journal horizon stalled > 180 s, everyone.
    HorizonStalledAll,
    /// Admission CLOSED: all witnesses/lineage of the journal lost (ADR-0001 §4а, §11).
    AdmissionClosed,
    /// Restore INCOMPLETE (ADR-0008 п. 14).
    RestoreIncomplete,
    /// seq range exhausted or overflow (§4а).
    SeqRangeExhausted,
    /// Cloned slot IDs (§4а).
    ClonedSlotId,
    /// Unknown lineage / unknown or lost authority record (§4а).
    UnknownLineage,
    /// Standby ahead of primary (§4а).
    StandbyAhead,
    /// Receipt mismatch or absent receipt (§4а).
    ReceiptMismatch,
    /// Partial authority rollback or any other detectable §4а case.
    AuthorityInconsistent,
    /// Required journal partition is missing (ADR-0001 §5, created 72 h ahead).
    PartitionMissing,
    /// The plan cache is loaded but holds no version effective at `accepted_at`.
    /// Only this case; an internally contradictory snapshot is `CpSnapshotInconsistent`.
    PlanVersionMissing,
    /// Internally contradictory control-plane snapshot (timezone floor date without
    /// its day start or the reverse, trial/past_due without `stops_at`, similar
    /// invariant violations): a consistency error an operator clears. Unlike the
    /// `received_at` coverage race (`ProjectSnapshot`, 5 s).
    CpSnapshotInconsistent,
    /// Control-plane registry reconcile during restore/promote (steps 1–11). Temporarily
    /// 15 s until 4-07 decides (ADR-0002 §10, open item).
    RegistryReconcile,
}
impl UnavailableReason {
    pub const ALL: [Self; 54] = [
        Self::EventIdRace,
        Self::BusinessKeyRace,
        Self::LsnBarrier,
        Self::GlobalCeiling,
        Self::LoadShed,
        Self::BodyBudget,
        Self::AdmissionGrantMissing,
        Self::CrashRecovery,
        Self::NoPrimary,
        Self::ReplicaWait,
        Self::PoolExhausted,
        Self::BeginDeadline,
        Self::AckDeadline,
        Self::CommitUnknown,
        Self::RoleTimeout,
        Self::DdlLockTimeout,
        Self::SaltStore,
        Self::DedupKeyStore,
        Self::SessionInvariant,
        Self::BackendKeyTtlExpired,
        Self::PlanCacheMissing,
        Self::StaleIfErrorPublicId,
        Self::StaleIfErrorPlan,
        Self::CacheMissTimeout,
        Self::CacheMissError,
        Self::ProjectSnapshot,
        Self::DiagnosticLookup,
        Self::DiagnosticReserve,
        Self::FailedLookupLimit,
        Self::PublicIdLookupLimit,
        Self::InvalidWriteInput,
        Self::JournalFull,
        Self::OrganizationJournalShare,
        Self::SideStagingPool,
        Self::OrganizationSideShare,
        Self::KeyBudget,
        Self::VolumeLow,
        Self::BudgetSnapshotStale,
        Self::BudgetSnapshotMissing,
        Self::SeedPending,
        Self::HorizonStalledQuotaStop,
        Self::HorizonStalledAll,
        Self::AdmissionClosed,
        Self::RestoreIncomplete,
        Self::SeqRangeExhausted,
        Self::ClonedSlotId,
        Self::UnknownLineage,
        Self::StandbyAhead,
        Self::ReceiptMismatch,
        Self::AuthorityInconsistent,
        Self::PartitionMissing,
        Self::PlanVersionMissing,
        Self::CpSnapshotInconsistent,
        Self::RegistryReconcile,
    ];

    pub const fn class(self) -> RetryClass {
        match self {
            Self::EventIdRace | Self::BusinessKeyRace | Self::LsnBarrier => RetryClass::Race,
            Self::GlobalCeiling
            | Self::LoadShed
            | Self::BodyBudget
            | Self::AdmissionGrantMissing
            | Self::CrashRecovery
            | Self::NoPrimary
            | Self::ReplicaWait
            | Self::PoolExhausted
            | Self::BeginDeadline
            | Self::AckDeadline
            | Self::CommitUnknown
            | Self::RoleTimeout
            | Self::DdlLockTimeout
            | Self::SaltStore
            | Self::DedupKeyStore
            | Self::SessionInvariant
            | Self::BackendKeyTtlExpired
            | Self::PlanCacheMissing
            | Self::StaleIfErrorPublicId
            | Self::StaleIfErrorPlan
            | Self::CacheMissTimeout
            | Self::CacheMissError
            | Self::ProjectSnapshot
            | Self::DiagnosticLookup
            | Self::DiagnosticReserve
            | Self::FailedLookupLimit
            | Self::PublicIdLookupLimit
            | Self::InvalidWriteInput => RetryClass::Transient,
            Self::JournalFull
            | Self::OrganizationJournalShare
            | Self::SideStagingPool
            | Self::OrganizationSideShare
            | Self::KeyBudget
            | Self::VolumeLow
            | Self::BudgetSnapshotStale
            | Self::BudgetSnapshotMissing
            | Self::SeedPending
            | Self::HorizonStalledQuotaStop
            | Self::HorizonStalledAll
            | Self::AdmissionClosed
            | Self::RestoreIncomplete
            | Self::SeqRangeExhausted
            | Self::ClonedSlotId
            | Self::UnknownLineage
            | Self::StandbyAhead
            | Self::ReceiptMismatch
            | Self::AuthorityInconsistent
            | Self::PartitionMissing
            | Self::PlanVersionMissing
            | Self::CpSnapshotInconsistent
            | Self::RegistryReconcile => RetryClass::Capacity,
        }
    }

    /// Closed `reason` label of `ingest_responses_total` for this cause (ADR-0001
    /// §11 «Метрика ответов приёма»). An explicit `match`, not `Debug`: renaming a
    /// variant must not silently change the metric contract that SLO rules and
    /// 4-08 read. Never sent to the client.
    pub const fn code(self) -> &'static str {
        match self {
            Self::EventIdRace => "event_id_race",
            Self::BusinessKeyRace => "business_key_race",
            Self::LsnBarrier => "lsn_barrier",
            Self::GlobalCeiling => "global_ceiling",
            Self::LoadShed => "load_shed",
            Self::BodyBudget => "body_budget",
            Self::AdmissionGrantMissing => "admission_grant_missing",
            Self::CrashRecovery => "crash_recovery",
            Self::NoPrimary => "no_primary",
            Self::ReplicaWait => "replica_wait",
            Self::PoolExhausted => "pool_exhausted",
            Self::BeginDeadline => "begin_deadline",
            Self::AckDeadline => "ack_deadline",
            Self::CommitUnknown => "commit_unknown",
            Self::RoleTimeout => "role_timeout",
            Self::DdlLockTimeout => "ddl_lock_timeout",
            Self::SaltStore => "salt_store",
            Self::DedupKeyStore => "dedup_key_store",
            Self::SessionInvariant => "session_invariant",
            Self::BackendKeyTtlExpired => "backend_key_ttl_expired",
            Self::PlanCacheMissing => "plan_cache_missing",
            Self::StaleIfErrorPublicId => "stale_if_error_public_id",
            Self::StaleIfErrorPlan => "stale_if_error_plan",
            Self::CacheMissTimeout => "cache_miss_timeout",
            Self::CacheMissError => "cache_miss_error",
            Self::ProjectSnapshot => "project_snapshot",
            Self::DiagnosticLookup => "diagnostic_lookup",
            Self::DiagnosticReserve => "diagnostic_reserve",
            Self::FailedLookupLimit => "failed_lookup_limit",
            Self::PublicIdLookupLimit => "public_id_lookup_limit",
            Self::InvalidWriteInput => "invalid_write_input",
            Self::JournalFull => "journal_full",
            Self::OrganizationJournalShare => "organization_journal_share",
            Self::SideStagingPool => "side_staging_pool",
            Self::OrganizationSideShare => "organization_side_share",
            Self::KeyBudget => "key_budget",
            Self::VolumeLow => "volume_low",
            Self::BudgetSnapshotStale => "budget_snapshot_stale",
            Self::BudgetSnapshotMissing => "budget_snapshot_missing",
            Self::SeedPending => "seed_pending",
            Self::HorizonStalledQuotaStop => "horizon_stalled_quota_stop",
            Self::HorizonStalledAll => "horizon_stalled_all",
            Self::AdmissionClosed => "admission_closed",
            Self::RestoreIncomplete => "restore_incomplete",
            Self::SeqRangeExhausted => "seq_range_exhausted",
            Self::ClonedSlotId => "cloned_slot_id",
            Self::UnknownLineage => "unknown_lineage",
            Self::StandbyAhead => "standby_ahead",
            Self::ReceiptMismatch => "receipt_mismatch",
            Self::AuthorityInconsistent => "authority_inconsistent",
            Self::PartitionMissing => "partition_missing",
            Self::PlanVersionMissing => "plan_version_missing",
            Self::CpSnapshotInconsistent => "cp_snapshot_inconsistent",
            Self::RegistryReconcile => "registry_reconcile",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A variant added to the enum but not to `ALL` fails here; `class` already
    /// refuses to compile without an arm for it.
    #[test]
    fn all_lists_every_declared_variant_once() {
        let source = include_str!("unavailable.rs");
        let body = source
            .split_once("pub enum UnavailableReason {")
            .and_then(|(_, rest)| rest.split_once("\n}\n"))
            .map(|(body, _)| body)
            .expect("enum body");
        let declared: Vec<_> = body
            .lines()
            .map(str::trim)
            .filter(|line| !line.starts_with("//") && !line.is_empty())
            .map(|line| line.trim_end_matches(',').to_owned())
            .collect();
        let listed: Vec<_> = UnavailableReason::ALL
            .iter()
            .map(|reason| format!("{reason:?}"))
            .collect();
        assert_eq!(declared, listed);
    }

    /// Reference list of the metric contract, written out by hand: a renamed or
    /// added variant fails here until a reviewer updates the published names.
    const CODES: [&str; 54] = [
        "event_id_race",
        "business_key_race",
        "lsn_barrier",
        "global_ceiling",
        "load_shed",
        "body_budget",
        "admission_grant_missing",
        "crash_recovery",
        "no_primary",
        "replica_wait",
        "pool_exhausted",
        "begin_deadline",
        "ack_deadline",
        "commit_unknown",
        "role_timeout",
        "ddl_lock_timeout",
        "salt_store",
        "dedup_key_store",
        "session_invariant",
        "backend_key_ttl_expired",
        "plan_cache_missing",
        "stale_if_error_public_id",
        "stale_if_error_plan",
        "cache_miss_timeout",
        "cache_miss_error",
        "project_snapshot",
        "diagnostic_lookup",
        "diagnostic_reserve",
        "failed_lookup_limit",
        "public_id_lookup_limit",
        "invalid_write_input",
        "journal_full",
        "organization_journal_share",
        "side_staging_pool",
        "organization_side_share",
        "key_budget",
        "volume_low",
        "budget_snapshot_stale",
        "budget_snapshot_missing",
        "seed_pending",
        "horizon_stalled_quota_stop",
        "horizon_stalled_all",
        "admission_closed",
        "restore_incomplete",
        "seq_range_exhausted",
        "cloned_slot_id",
        "unknown_lineage",
        "standby_ahead",
        "receipt_mismatch",
        "authority_inconsistent",
        "partition_missing",
        "plan_version_missing",
        "cp_snapshot_inconsistent",
        "registry_reconcile",
    ];

    #[test]
    fn codes_match_the_reference_list_in_order_of_all() {
        let actual: Vec<_> = UnavailableReason::ALL.map(UnavailableReason::code).to_vec();
        assert_eq!(actual, CODES);
    }

    #[test]
    fn codes_are_unique_closed_snake_case_names() {
        let unique: std::collections::BTreeSet<_> = CODES.iter().collect();
        assert_eq!(unique.len(), CODES.len());
        for code in CODES {
            assert!(
                code.bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
                    && !code.starts_with('_')
                    && !code.ends_with('_'),
                "{code}"
            );
        }
    }
}

//! Journal consumer: enrichment and deterministic writes to ClickHouse (ADR-0006).
//!
//! Ticket 3-01 lands the control-plane night retention job under `cp_collector`.
//! Ticket 3-02 S3 lands the pure mapping g(j), tagged checkpoint producer and
//! idempotent RowBinary writes. Ticket 3-02 S4 lands the §8 read → LSN → CH →
//! checkpoint → `commit_processing` cycle library under [`journal`]. Ticket
//! 3-02 S5 lands quarantine/retries/registry/startup and registers the
//! processing job in the worker binary. Ticket 3-02 S6 lands registry jobs,
//! deleted-key filter/hold semantics and the `test-hooks` worker clock.
//! Ticket 3-02 S7 lands the day builder, night `agg_day` verify, freeze digests
//! and worker-side restore-position min.
//! Ticket 3-13 lands quarantine reprocess (library; CLI/ops wiring in ops/cli).
//! Ticket 4-06 S7 lands the `journal_purge` deletion step under [`deletion`].
//! Ticket 4-07 S20 lands the nightly staging raw floor move under [`staging_floor`].

pub mod batch;
pub mod builder;
pub mod checkpoint;
pub mod clock;
pub mod deletion;
pub mod errors;
pub mod job;
pub mod journal;
pub mod mapping;
pub mod registry;
pub mod registry_jobs;
pub mod reprocess;
pub mod resilience;
pub mod restore_position;
pub mod retention;
pub mod staging_floor;
pub mod startup;
pub mod write;

// The RowBinary mirror also backs the `test-hooks` encoder below (3-07 S7).
#[cfg(any(test, feature = "test-hooks"))]
#[cfg_attr(not(test), allow(dead_code))]
mod rowbinary;

/// RowBinary bytes of one raw row, as the writer sends them to ClickHouse.
/// `test-hooks` only: the e2e harness freezes the golden rows of a
/// `mapping_v` and checks a later worker maps the frozen journal records to
/// the same bytes (ADR-0006 «Проверка» п. 9, 3-07 S7).
#[cfg(feature = "test-hooks")]
pub fn raw_event_rowbinary(row: &mapping::RawEvent) -> Result<Vec<u8>, String> {
    rowbinary::encode(row).map_err(|error| error.to_string())
}

pub use batch::{
    BatchProfile, BatchProfileError, CH_TIMEOUT, EMPTY_CHECKPOINT, HARD_FLUSH, InFlightGate,
    MAX_BYTES, MAX_IN_FLIGHT, MAX_ORGS_PER_PACKET, MAX_ROWS, PacketAccumulator, SOFT_FLUSH,
    WATERMARK_LAG,
};
pub use builder::{
    AGG_DAY_VERIFY_MISMATCH_CODE, AggDayMarker, AggDaySnapshot, BuildChError, BuildDayRequest,
    BuilderCounts, BuilderError, CURRENT_METRICS_V, DayBuild, DayBuilder, DayTotals,
    FrozenDayDigest, ProjectDay, REPLACE_ORDER, ScheduledDayBuilder, SourceCursor, VerifyOutcome,
    build_day, builder_paused, cleanup_scratch, compare_day, day_end_exclusive, day_is_closed,
    dim_hash_from_rows, freeze_digest, invalidate_agg_day_markers, needs_rebuild,
    night_verify_dates, replace_day, smoke_builder_no_raw_delete, strip_deleted_keys,
};
pub use checkpoint::{
    CheckpointError, CheckpointOrigin, CheckpointRow, IngestCheckpoint, PositionKind,
    validate_checkpoint,
};
#[cfg(feature = "test-hooks")]
pub use clock::set_clock as set_worker_clock;
pub use clock::{now as worker_now, override_or as worker_clock_override_or};
pub use errors::{WriteClass, classify_clickhouse_error};
pub use job::{CycleAlive, CycleAliveProbe, ProcessingJob};
pub use journal::{
    BarrierError, CasError, CommitArgs, CursorPosition, CycleDeps, CycleError, CycleReceipt,
    EXPOSURE_KEYS, ExposureMode, ExposureV1, HighwaterView, LeaderError, LeaderSession, LeaderTurn,
    LoadedEvent, LowerShape, OrgBytesDelta, Origin, PositionStarts, ReadError, RestartState,
    RestartTracker, SnapshotMeta, TimestampState, WatermarkRing, accepted_at_lower_bound,
    apply_org_bytes, begin_cas_txn, bump_restart, close_snapshot, commit_processing, commit_txn,
    durable_ch_before_cas, event_select_sql, fetch_events, load_restart, lower_shape,
    open_snapshot, processing_leader_try, published_degraded, require_flush_lsn, require_org_limit,
    reset_worker_restart, rollback_txn, run_once, trim_packet, trim_packet_with_clock,
    validate_snapshot_origins, wait_for_flush, write_checkpoint_only,
};
pub use mapping::{
    BillClass, CURRENT_MAPPING_V, EnvKind, JournalEvent, MappedRow, MappingError, QuarantineRow,
    RawEvent, RawTarget, SourceClass, map_journal_event, quarantine_row, t_raw, ver,
};
pub use registry::{
    ORPHAN_AFTER, OrphanNote, OrphanTracker, RegistryCache, RegistryError, RegistrySnapshot,
    SNAPSHOT_MAX_AGE, SNAPSHOT_STATEMENT_TIMEOUT, load_snapshot, sqlx_error_class,
};
pub use registry_jobs::{
    EVENT_NAMES_DAILY_LIMIT, EXCLUDED_CARDINALITY, ExistingPropertyKey, HIGH_CARDINALITY, HoldSet,
    KeyAdmission, LIVE_KEY_LIMIT, ObservedEventName, ObservedPropertyKey,
    REGISTRY_JOB_UNKNOWN_PROJECT_ROWS_COUNTER, RegistryJobCounts, RegistryJobError, RegistryJobs,
    ScheduledRegistryJobs, admit_new_key, is_id_like_name, plan_event_names, plan_property_keys,
    zero_unknown_project_series,
};
pub use reprocess::{
    QuarantineKeyset, REFUSE_LEGACY_JOURNAL_FIELDS, REFUSE_MAPPING_V_MISMATCH, ReprocessCandidate,
    ReprocessCounts, ReprocessError, ReprocessHoldFilter, ReprocessPlan, ReprocessStopAfter,
    apply_reprocess, count_quarantine, delete_quarantine_event_ids, fetch_quarantine,
    is_legacy_quarantine_row, is_refuse_only_page, plan_reprocess,
};
pub use resilience::{
    BisectOutcome, MAPPING_ATTEMPTS, MAPPING_PANIC_CODE, ResilienceError, RestartPlan,
    SAFEGUARD_HOUR_MAX, SAFEGUARD_PACKET_MIN, SAFEGUARD_SHARE, SINGLE_ROW_AFTER_RESTARTS,
    SafeguardState, WORKER_CRASH_CODE, classify_row, crash_quarantine, finish_batch_tail,
    insert_raw_with_bisect, map_or_quarantine, map_or_quarantine_with, safeguard_should_stop,
    write_raw_lanes_with_bisect,
};
pub use restore_position::{
    ConsumerCursor, FrozenCutView, JournalPos, NormalizedCursor, RestoreOrigin,
    RestorePositionError, min_raw_before_normalization, normalize_then_worker_min, rebase_position,
    worker_min,
};
pub use retention::{
    NightlyRetention, RetentionCounts, RetentionError, RetentionJob, paid_floor_targets,
    trial_floor_targets,
};
pub use startup::{
    CHECKPOINT_OVERLAP, StartupError, UncleanRollbackPlan, check_or_plan_rollback,
    clickhouse_is_unclean, fetch_overlap_checkpoint, max_mapping_v, plan_to_checkpoint,
    refuse_unclean, require_mapping_compatible,
};
pub use write::{
    AnalyticsWriteError, AnalyticsWriter, DirtyDayRow, RawInsertFault, WriteBatch, WriteStopAfter,
};

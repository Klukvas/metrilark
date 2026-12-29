//! Operational tasks: retention, deletion lifecycle, backups and restore checks
//! (ADR-0007, ADR-0008). Stage 4 fills most of this crate.
//!
//! Ticket 3-13: quarantine reprocess orchestration under `cp_operator_cli` —
//! maintenance pause guard (per batch), REPEATABLE READ registry/hold snapshot,
//! batch apply under ClickHouse `reprocess`, and `operator_event` audit (no payload).
//!
//! Ticket 4-07: restore steps in [`restore`], one module per database role.
//!
//! Ticket 4-08: the operator's ingest pause of one environment in
//! [`ingest_pause`] (decision 2-24), the suppression list entry removal in
//! [`email_unsuppress`] and the planned maintenance letters in
//! [`maintenance_notice`], the plan of an existing organization in
//! [`org_plan`], all under `cp_operator_cli`; `metrilark failover`
//! in [`failover`]: the restore steps of 4-07 in the order of ADR-0001 §4.

pub use metrilark_processing::{
    QuarantineKeyset, REFUSE_LEGACY_JOURNAL_FIELDS, REFUSE_MAPPING_V_MISMATCH, ReprocessCandidate,
    ReprocessCounts, ReprocessError, ReprocessHoldFilter, ReprocessPlan, ReprocessStopAfter,
    apply_reprocess, count_quarantine, delete_quarantine_event_ids, fetch_quarantine,
    is_legacy_quarantine_row, is_refuse_only_page, plan_reprocess,
};

pub mod backup;
pub mod email_unsuppress;
pub mod failover;
pub mod fencing;
pub mod host;
pub mod ingest_pause;
pub mod maintenance_notice;
pub mod org_plan;
pub mod probe_org;
mod reprocess_ops;
pub mod restore;

pub use reprocess_ops::{
    DEFAULT_REPROCESS_BATCH_SIZE, MaintenancePauseError, OperatorAuditError, ReprocessAudit,
    ReprocessContextError, ReprocessOperatorContext, ReprocessRunError, ReprocessRunOptions,
    ReprocessRunResult, ReprocessStopReason, assert_reprocess_maintenance_pause,
    load_reprocess_context, load_reprocess_snapshot, reprocess_paused, run_quarantine_reprocess,
    write_reprocess_audit,
};

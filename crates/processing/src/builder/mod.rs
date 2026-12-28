//! Day builder, night `agg_day` verify and freeze digests (3-02 S7 / ADR-0006 §6).

mod ch;
mod compute;
#[cfg(feature = "test-hooks")]
pub mod crash;
#[cfg(test)]
mod engagement_tests;
mod freeze;
mod job;
mod plan;
mod rows;
mod schedule;
mod stored;
mod verify;

pub use compute::{DayBuild, build_day, strip_deleted_keys};
pub use freeze::{DayTotals, FrozenDayDigest, dim_hash_from_rows, freeze_digest};
pub use job::{
    AGG_DAY_VERIFY_MISMATCH_CODE, BuilderCounts, BuilderError, DayBuilder,
    smoke_builder_no_raw_delete,
};
pub use plan::{
    AggDayMarker, CURRENT_METRICS_V, ProjectDay, SourceCursor, builder_paused, day_end_exclusive,
    day_is_closed, needs_rebuild,
};
pub use rows::{Agg15mRow, AggDayRow, AggDimRow, DiagDailyRow, VisitRow};
pub use schedule::ScheduledDayBuilder;
pub use stored::{agg_totals, dim_rows, newest_checkpoint_source, stored_agg_day, stored_agg_days};
pub use verify::{AggDaySnapshot, VerifyOutcome, compare_day, night_verify_dates};

pub use ch::{
    BuildChError, BuildDayRequest, REPLACE_ORDER, cleanup_scratch, invalidate_agg_day_markers,
    recompute_agg_day_snapshot, replace_day,
};

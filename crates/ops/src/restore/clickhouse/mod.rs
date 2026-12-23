//! `metrilark ch restore` (ADR-0006 §10, ADR-0008 п. 14 steps 12–14; 4-07 S21).
//!
//! One module per runbook step; each is a library step that `restore run`
//! (4-07 S23) calls in order, and the CLI runs for a ClickHouse-only loss:
//!
//! | §10 step | module | ClickHouse user |
//! | --- | --- | --- |
//! | 2 load, decrypt, schema at N, `--data`, head | [`load`] | `metrilark` (operator host) |
//! | 3 the whole deletion registry | [`registry_pass`] | `maint` |
//! | 4 checkpoint `written_at ≤ max − 10 min`, normalize | [`checkpoint`] | `metrilark` |
//! | 5 lost tail, ADR-0001 §4а only | [`lost_tail`] | `metrilark` |
//! | 7–8 rebuild days closed 48 h before the cut, `OPTIMIZE` | [`rebuild`] | `builder`, `metrilark` |
//! | 9 / п. 14 step 13 floors from partitions, staging `unknown_since` | [`floors`] | `metrilark` |
//! | 10–11 / п. 14 step 14 `data_gaps`, `agg_day` check | [`gaps`] | `metrilark` |
//!
//! The cursor rollback of §10 step 4 is [`rollback`] (pure decision) over
//! `restore::journal::rollback` (the write under the journal `failover`
//! login); step 7 onward runs after the worker replayed.
//!
//! Step 1 (reads closed) and step 12 (reads open after `restore verify`) are
//! pauses of the `restore run` driver (S22/S23); step 6 is the worker's own
//! replay (S18), which picks `already_covered` from the journal itself.
//! Trial-retention never runs here (§10 step 3). Control-plane writes of
//! steps 13–14 live in `restore::cp_restore` (role by path).

pub mod checkpoint;
pub mod floors;
pub mod gaps;
pub mod load;
pub mod lost_tail;
pub mod rebuild;
pub mod registry_pass;
pub mod rollback;
pub mod rollback_run;

use metrilark_processing::builder::BuilderError;
use metrilark_processing::deletion::ch::MaintError;
use metrilark_processing::{RestorePositionError, StartupError};

/// A STOP of `ch restore`: every variant leaves the restore incomplete and
/// reads closed; the operator reads the stable code.
#[derive(Debug, thiserror::Error)]
pub enum ChRestoreError {
    #[error("clickhouse: {0}")]
    ClickHouse(#[from] clickhouse::error::Error),
    #[error("clickhouse maint: {0}")]
    Maint(#[from] MaintError),
    #[error("restore position: {0}")]
    Position(#[from] RestorePositionError),
    #[error("checkpoint: {0}")]
    Startup(#[from] StartupError),
    #[error("builder: {0}")]
    Builder(#[from] BuilderError),
    #[error("copy manifest: {0}")]
    Manifest(&'static str),
    #[error("copy schema version {copy} is newer than this binary ({binary})")]
    CopyNewerThanBinary { copy: u64, binary: u64 },
    #[error("copy loader exited with {0:?}")]
    Loader(Option<i32>),
    #[error("no ClickHouse checkpoint older than the FREEZE overlap")]
    NoCheckpoint,
    #[error("mutation {id} on {table} failed or vanished")]
    MutationFailed { table: &'static str, id: String },
    #[error("mutations still running after the wait")]
    MutationTimeout,
    #[error("registry rows remain after {rounds} passes")]
    RegistryNotClean { rounds: usize },
    #[error("lost tail not proven: {0}")]
    LostTailUnproven(&'static str),
    #[error("agg_day differs from raw on {days} rebuilt day(s)")]
    AggDayMismatch { days: usize },
    /// A sub-step that lacks an input nothing produces yet (the verified cut
    /// of a journal promotion, S23c) or a precondition the operator controls;
    /// the code is the operator-facing name.
    #[error("refused: {0}")]
    Refused(&'static str),
    /// The journal could not be read or written; the class is the code.
    #[error("journal: {0}")]
    Journal(&'static str),
}

impl ChRestoreError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::ClickHouse(_) => "ch_restore_clickhouse",
            Self::Maint(error) => error.code(),
            Self::Position(_) => "ch_restore_position_closed",
            Self::Startup(_) => "ch_restore_checkpoint",
            Self::Builder(_) => "ch_restore_builder",
            Self::Manifest(_) => "ch_restore_manifest",
            Self::CopyNewerThanBinary { .. } => "ch_restore_copy_newer_than_binary",
            Self::Loader(_) => "ch_restore_loader_failed",
            Self::NoCheckpoint => "ch_restore_no_checkpoint",
            Self::MutationFailed { .. } => "ch_restore_mutation_failed",
            Self::MutationTimeout => "ch_restore_mutation_timeout",
            Self::RegistryNotClean { .. } => "ch_restore_registry_not_clean",
            Self::LostTailUnproven(_) => "ch_restore_lost_tail_incomplete",
            Self::AggDayMismatch { .. } => "ch_restore_agg_day_mismatch",
            Self::Refused(code) | Self::Journal(code) => code,
        }
    }
}

//! Shared aggregate version and source cursor stamped into `agg_day`.

/// Current aggregate definition version (`metrics.md`).
pub const CURRENT_METRICS_V: u16 = 1;

/// Cursor tuple compared as `(epoch, txid, seq)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceCursor {
    pub epoch: u32,
    pub txid: u64,
    pub seq: i64,
}

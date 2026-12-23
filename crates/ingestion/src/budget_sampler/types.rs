//! Positions, origins and the fail-closed readiness of a cycle (ADR-0001 §8, R3;
//! 2-01 S6 D1, D4).
use chrono::{DateTime, Utc};
use uuid::Uuid;

/// A real journal position `(txid, seq)`. The bottom position ⊥ is `None` of
/// an `Option<Position>`: smaller than every real pair, never `(NULL, NULL)`
/// in a tuple comparison (each SQL shape has its own bottom branch).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position {
    pub txid: u64,
    pub seq: i64,
}

impl Position {
    /// `xid8` text (decimal) and `seq` as read; a partial pair is not a position.
    pub fn from_columns(
        txid: Option<&str>,
        seq: Option<i64>,
    ) -> Result<Option<Self>, &'static str> {
        match (txid, seq) {
            (None, None) => Ok(None),
            (Some(text), Some(seq)) => Ok(Some(Self {
                txid: parse_xid8(text).ok_or("xid8_unparsable")?,
                seq,
            })),
            _ => Err("partial_position"),
        }
    }

    /// The `xid8` bind value (text, cast by `$n::xid8` in SQL).
    pub fn txid_text(self) -> String {
        self.txid.to_string()
    }
}

/// `xid8` as decimal text (`pg_snapshot_xmin(...)::text`, `txid::text`).
pub fn parse_xid8(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Bind values of a possibly-bottom position: both NULL for ⊥.
pub fn position_binds(position: Option<Position>) -> (Option<String>, Option<i64>) {
    match position {
        Some(position) => (Some(position.txid_text()), Some(position.seq)),
        None => (None, None),
    }
}

/// Dataset, activation and epoch of a journal position (provenance, §8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Origin {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub epoch: i32,
}

/// A cursor row: origin plus a possibly-bottom position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub origin: Origin,
    pub position: Option<Position>,
}

/// `journal_meta` as the sampler needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meta {
    pub origin: Origin,
    pub generation: i32,
    pub active: bool,
    pub operation_pending: bool,
}

/// Why a cycle writes nothing (D1): the next step belongs to 2-03 or 4-07.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AwaitReason {
    NotBootstrapped,
    NotActive,
    OperationPending,
    SeedPresent,
    CursorMissing,
    ForeignCursorOrigin,
}

impl AwaitReason {
    pub const fn code(self) -> &'static str {
        match self {
            Self::NotBootstrapped => "not_bootstrapped",
            Self::NotActive => "not_active",
            Self::OperationPending => "operation_pending",
            Self::SeedPresent => "seed_present",
            Self::CursorMissing => "cursor_missing",
            Self::ForeignCursorOrigin => "foreign_cursor_origin",
        }
    }
}

/// Outcome of the fail-closed state check of one cycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    /// Incoherent seed or cursor provenance: stop publication.
    Closed,
    /// Count from this cursor (its origin equals `journal_meta`).
    Ready(Cursor),
    /// Generation 1, active, no operation, no row yet: insert the ⊥ cursor.
    InitCursor(Origin),
    /// Write nothing; the snapshot ages and admission closes after 30 s.
    AwaitingSeed(AwaitReason),
}

/// Proven seed metadata from the singleton global snapshot row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeedState {
    /// No seed field anywhere: genesis (generation 1) or not seeded yet.
    Absent,
    Held {
        target: Origin,
    },
    Staged {
        target: Origin,
    },
    Verified {
        target: Origin,
        cut: Cursor,
        seeded_epoch: i32,
    },
    Malformed,
}

// Existing S6 callers supplied only presence. Presence alone cannot authorize a seed.
impl From<bool> for SeedState {
    fn from(present: bool) -> Self {
        if present {
            Self::Malformed
        } else {
            Self::Absent
        }
    }
}

/// Admission to counting is checked in both the read snapshot and write guard.
pub fn readiness(
    meta: Option<Meta>,
    cursor: Option<Cursor>,
    seed: impl Into<SeedState>,
) -> Readiness {
    let Some(meta) = meta else {
        return Readiness::AwaitingSeed(AwaitReason::NotBootstrapped);
    };
    if !meta.active {
        return Readiness::AwaitingSeed(AwaitReason::NotActive);
    }
    let seed = seed.into();
    if meta.operation_pending && !seeds_meta(seed, meta) {
        return Readiness::AwaitingSeed(AwaitReason::OperationPending);
    }
    match seed {
        SeedState::Malformed => return Readiness::Closed,
        SeedState::Held { target } | SeedState::Staged { target } => {
            return if target == meta.origin {
                Readiness::AwaitingSeed(AwaitReason::SeedPresent)
            } else {
                Readiness::Closed
            };
        }
        SeedState::Verified {
            target,
            cut,
            seeded_epoch,
        } => {
            if target.dataset_id == meta.origin.dataset_id && target.epoch < meta.origin.epoch {
                return Readiness::AwaitingSeed(AwaitReason::SeedPresent);
            }
            if target != meta.origin || cut.origin != target || seeded_epoch != target.epoch {
                return Readiness::Closed;
            }
            return match cursor {
                Some(cursor) if cursor.origin == target && cursor.position >= cut.position => {
                    Readiness::Ready(cursor)
                }
                _ => Readiness::Closed,
            };
        }
        SeedState::Absent => {}
    }
    if meta.generation != 1 || meta.origin.epoch != 1 {
        return Readiness::AwaitingSeed(AwaitReason::SeedPresent);
    }
    match cursor {
        Some(cursor) if cursor.origin == meta.origin => Readiness::Ready(cursor),
        Some(_) => Readiness::Closed,
        None => Readiness::InitCursor(meta.origin),
    }
}

/// Every generation after the first keeps its `operation_id` (DDL 2-01
/// `journal_meta_operation_check`; publish retains it for exact retry), so a
/// present operation alone would block counting forever after a restore. A
/// verified marker for exactly this activation proves that operation's seed
/// finished; the cut and cursor are still checked by the caller.
fn seeds_meta(seed: SeedState, meta: Meta) -> bool {
    matches!(seed, SeedState::Verified { target, .. } if meta.generation > 1 && target == meta.origin)
}

/// What one committed cycle counted; handed to [`super::SamplerCycleHook`]
/// inside the cycle transaction, before COMMIT. Sizes only, no row content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CycleDelta {
    pub origin: Origin,
    /// Cursor before the cycle (⊥ = `None`).
    pub from: Option<Position>,
    /// Cursor after the cycle; equals `from` when nothing was read.
    pub to: Option<Position>,
    /// Journal rows in `(from, to]`, all with `txid < horizon`.
    pub rows: i64,
    pub record_bytes: i64,
    /// `h = pg_snapshot_xmin` of the cycle snapshot.
    pub horizon: u64,
    /// `T_k`: primary `clock_timestamp()` taken before the snapshot.
    pub observed_at: DateTime<Utc>,
}

/// Process-level state of one sampler instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SamplerState {
    /// Not connected or not holding the session lock `(10601, 5)`: heartbeat only.
    Follower,
    /// Leader before the start-up recount succeeded: the global row stays as is.
    Recounting,
    /// Leader, fail closed: nothing is written (D1).
    AwaitingSeed(AwaitReason),
    /// Leader, epochs of `journal_cursor` and `sampler_cursor` differ (D4).
    Closed,
    /// Leader counting and publishing every cycle.
    Active,
}

impl SamplerState {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Follower => "follower",
            Self::Recounting => "recounting",
            Self::AwaitingSeed(_) => "awaiting_seed",
            Self::Closed => "closed",
            Self::Active => "active",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AwaitReason, Cursor, Meta, Origin, Position, Readiness, parse_xid8, position_binds,
        readiness,
    };
    use uuid::Uuid;

    fn origin(epoch: i32) -> Origin {
        Origin {
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(u128::try_from(epoch).expect("epoch") + 10),
            epoch,
        }
    }

    fn meta(generation: i32) -> Meta {
        Meta {
            origin: origin(generation),
            generation,
            active: true,
            operation_pending: false,
        }
    }

    #[test]
    fn positions_parse_only_complete_decimal_pairs() {
        assert_eq!(Position::from_columns(None, None), Ok(None));
        assert_eq!(
            Position::from_columns(Some("101"), Some(7)),
            Ok(Some(Position { txid: 101, seq: 7 }))
        );
        assert_eq!(
            Position::from_columns(Some("101"), None),
            Err("partial_position")
        );
        assert_eq!(
            Position::from_columns(None, Some(1)),
            Err("partial_position")
        );
        assert_eq!(
            Position::from_columns(Some("-1"), Some(1)),
            Err("xid8_unparsable")
        );
        assert_eq!(parse_xid8("18446744073709551615"), Some(u64::MAX));
        assert_eq!(parse_xid8("18446744073709551616"), None);
        assert_eq!(parse_xid8(""), None);
        assert_eq!(parse_xid8(" 1"), None);
        assert_eq!(position_binds(None), (None, None));
        assert_eq!(
            position_binds(Some(Position { txid: 5, seq: 9 })),
            (Some("5".to_owned()), Some(9))
        );
        assert!(Position { txid: 5, seq: 9 } < Position { txid: 6, seq: 1 });
    }

    #[test]
    fn readiness_fails_closed_except_for_an_own_cursor() {
        let own = Cursor {
            origin: origin(1),
            position: None,
        };
        assert_eq!(
            readiness(Some(meta(1)), Some(own), false),
            Readiness::Ready(own)
        );
        assert_eq!(
            readiness(Some(meta(1)), None, false),
            Readiness::InitCursor(origin(1))
        );
        let cases = [
            (None, Some(own), false, AwaitReason::NotBootstrapped),
            (
                Some(Meta {
                    active: false,
                    ..meta(1)
                }),
                Some(own),
                false,
                AwaitReason::NotActive,
            ),
            (
                Some(Meta {
                    operation_pending: true,
                    ..meta(1)
                }),
                Some(own),
                false,
                AwaitReason::OperationPending,
            ),
            (Some(meta(2)), None, false, AwaitReason::SeedPresent),
            (Some(meta(2)), Some(own), false, AwaitReason::SeedPresent),
        ];
        for (meta, cursor, seed, reason) in cases {
            assert_eq!(
                readiness(meta, cursor, seed),
                Readiness::AwaitingSeed(reason),
                "{reason:?}"
            );
        }
    }
    #[test]
    fn verified_marker_requires_exact_origin_and_a_bottom_safe_cursor() {
        use super::SeedState;
        let target = origin(2);
        let bottom = Cursor {
            origin: target,
            position: None,
        };
        let cut = Cursor {
            origin: target,
            position: Some(Position { txid: 100, seq: 1 }),
        };
        let seed = |cut| SeedState::Verified {
            target,
            cut,
            seeded_epoch: 2,
        };
        assert_eq!(
            readiness(Some(meta(2)), Some(bottom), seed(bottom)),
            Readiness::Ready(bottom)
        );
        assert_eq!(
            readiness(Some(meta(2)), Some(bottom), seed(cut)),
            Readiness::Closed
        );
        let ahead = Cursor {
            position: Some(Position { txid: 110, seq: 1 }),
            ..cut
        };
        assert_eq!(
            readiness(Some(meta(2)), Some(ahead), seed(cut)),
            Readiness::Ready(ahead)
        );
        assert_eq!(
            readiness(Some(meta(3)), Some(ahead), seed(cut)),
            Readiness::AwaitingSeed(AwaitReason::SeedPresent)
        );
        assert_eq!(
            readiness(
                Some(meta(2)),
                Some(Cursor {
                    origin: origin(1),
                    ..cut
                }),
                seed(cut)
            ),
            Readiness::Closed
        );
        assert_eq!(
            readiness(Some(meta(2)), None, SeedState::Malformed),
            Readiness::Closed
        );
        assert_eq!(
            readiness(Some(meta(2)), Some(ahead), SeedState::Held { target }),
            Readiness::AwaitingSeed(AwaitReason::SeedPresent)
        );
        assert_eq!(
            readiness(Some(meta(2)), Some(ahead), SeedState::Staged { target }),
            Readiness::AwaitingSeed(AwaitReason::SeedPresent)
        );
        let published = Meta {
            operation_pending: true,
            ..meta(2)
        };
        assert_eq!(
            readiness(Some(published), Some(ahead), seed(cut)),
            Readiness::Ready(ahead),
            "the retained generation operation is finished by its verified seed"
        );
        assert_eq!(
            readiness(Some(published), Some(bottom), seed(cut)),
            Readiness::Closed
        );
        for pending in [
            SeedState::Absent,
            SeedState::Held { target },
            SeedState::Staged { target },
        ] {
            assert_eq!(
                readiness(Some(published), Some(ahead), pending),
                Readiness::AwaitingSeed(AwaitReason::OperationPending)
            );
        }
        assert_eq!(
            readiness(
                Some(Meta {
                    operation_pending: true,
                    ..meta(3)
                }),
                Some(ahead),
                seed(cut)
            ),
            Readiness::AwaitingSeed(AwaitReason::OperationPending),
            "a marker of an older generation never finishes a newer operation"
        );
        assert_eq!(
            readiness(
                Some(meta(1)),
                Some(Cursor {
                    origin: origin(2),
                    ..bottom
                }),
                SeedState::Absent
            ),
            Readiness::Closed
        );
    }
}

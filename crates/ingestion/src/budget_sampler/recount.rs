//! Start-up recount arithmetic (2-01 S6, D4).
//!
//! In one REPEATABLE READ snapshot S, with `J = journal_cursor` and
//! `Sc = sampler_cursor` of the same origin:
//! `org_accepted_bytes(org, lane) := processed(S) + Σ(J, Sc] − Σ(Sc, J]`,
//! where only one of the two intervals is non-empty and ⊥ means "no lower
//! predicate". The sums come aggregated from the server; this module only
//! combines them with checked `i64` arithmetic and refuses negative results.
use super::lane::Lane;
use super::types::{Cursor, Position};
use std::collections::BTreeMap;
use uuid::Uuid;

/// Which journal interval the server sums and with which sign.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interval {
    /// `J = Sc`: nothing to add or subtract.
    Empty,
    /// Rows the sampler counted that the worker has not processed: `+Σ(lower, upper]`.
    Add {
        lower: Option<Position>,
        upper: Position,
    },
    /// Rows processed that the sampler has not counted yet: `−Σ(lower, upper]`.
    Subtract {
        lower: Option<Position>,
        upper: Position,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RecountError {
    /// Origins of `journal_cursor` and `sampler_cursor` differ: CLOSED (D4).
    #[error("budget_sampler_recount_foreign_epoch")]
    ForeignEpoch,
    /// A sum left the `bigint` range.
    #[error("budget_sampler_recount_overflow")]
    Overflow,
    /// processed + interval < 0: the counters contradict the cursors.
    #[error("budget_sampler_recount_negative")]
    Negative,
    /// A lane code outside 1, 2 in a server row.
    #[error("budget_sampler_recount_lane")]
    UnknownLane,
}

impl RecountError {
    pub const fn code(self) -> &'static str {
        match self {
            Self::ForeignEpoch => "budget_sampler_recount_foreign_epoch",
            Self::Overflow => "budget_sampler_recount_overflow",
            Self::Negative => "budget_sampler_recount_negative",
            Self::UnknownLane => "budget_sampler_recount_lane",
        }
    }
}

/// The signed interval between `J` and `Sc` (ADR-0001 §8 bottom rules).
pub fn interval(journal: Cursor, sampler: Cursor) -> Result<Interval, RecountError> {
    if journal.origin != sampler.origin {
        return Err(RecountError::ForeignEpoch);
    }
    Ok(match (journal.position, sampler.position) {
        (None, None) => Interval::Empty,
        (j, Some(sc)) if j.is_none_or(|j| j < sc) => Interval::Add {
            lower: j,
            upper: sc,
        },
        (Some(j), sc) if sc.is_none_or(|sc| sc < j) => Interval::Subtract {
            lower: sc,
            upper: j,
        },
        _ => Interval::Empty,
    })
}

/// One `(organization, lane)` amount from the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaneBytes {
    pub organization_id: Uuid,
    pub lane_code: i16,
    pub bytes: i64,
}

/// The recounted `org_accepted_bytes` rows, ordered by `(organization, lane)`.
pub fn combine(
    processed: &[LaneBytes],
    interval: Interval,
    sums: &[LaneBytes],
) -> Result<Vec<LaneBytes>, RecountError> {
    let sign_negative = matches!(interval, Interval::Subtract { .. });
    let mut totals: BTreeMap<(Uuid, Lane), i64> = BTreeMap::new();
    for row in processed {
        add(&mut totals, row, false)?;
    }
    if interval != Interval::Empty {
        for row in sums {
            add(&mut totals, row, sign_negative)?;
        }
    }
    totals
        .into_iter()
        .map(|((organization_id, lane), bytes)| {
            if bytes < 0 {
                return Err(RecountError::Negative);
            }
            Ok(LaneBytes {
                organization_id,
                lane_code: lane.code(),
                bytes,
            })
        })
        .collect()
}

fn add(
    totals: &mut BTreeMap<(Uuid, Lane), i64>,
    row: &LaneBytes,
    negative: bool,
) -> Result<(), RecountError> {
    let lane = Lane::from_code(row.lane_code).ok_or(RecountError::UnknownLane)?;
    let entry = totals.entry((row.organization_id, lane)).or_insert(0);
    let next = if negative {
        entry.checked_sub(row.bytes)
    } else {
        entry.checked_add(row.bytes)
    };
    *entry = next.ok_or(RecountError::Overflow)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Interval, LaneBytes, RecountError, combine, interval};
    use crate::budget_sampler::types::{Cursor, Origin, Position};
    use uuid::Uuid;

    const ORIGIN: Origin = Origin {
        dataset_id: Uuid::from_u128(1),
        activation_id: Uuid::from_u128(2),
        epoch: 1,
    };

    fn cursor(position: Option<(u64, i64)>) -> Cursor {
        Cursor {
            origin: ORIGIN,
            position: position.map(|(txid, seq)| Position { txid, seq }),
        }
    }

    fn row(organization: u128, lane_code: i16, bytes: i64) -> LaneBytes {
        LaneBytes {
            organization_id: Uuid::from_u128(organization),
            lane_code,
            bytes,
        }
    }

    #[test]
    fn interval_direction_follows_the_cursor_order_with_bottom_lowest() {
        let p = |t, s| Position { txid: t, seq: s };
        assert_eq!(interval(cursor(None), cursor(None)), Ok(Interval::Empty));
        assert_eq!(
            interval(cursor(Some((5, 1))), cursor(Some((5, 1)))),
            Ok(Interval::Empty)
        );
        assert_eq!(
            interval(cursor(None), cursor(Some((5, 1)))),
            Ok(Interval::Add {
                lower: None,
                upper: p(5, 1)
            })
        );
        assert_eq!(
            interval(cursor(Some((5, 1))), cursor(None)),
            Ok(Interval::Subtract {
                lower: None,
                upper: p(5, 1)
            })
        );
        assert_eq!(
            interval(cursor(Some((5, 1))), cursor(Some((7, 3)))),
            Ok(Interval::Add {
                lower: Some(p(5, 1)),
                upper: p(7, 3)
            })
        );
        assert_eq!(
            interval(cursor(Some((7, 3))), cursor(Some((7, 2)))),
            Ok(Interval::Subtract {
                lower: Some(p(7, 2)),
                upper: p(7, 3)
            })
        );
        let foreign = Cursor {
            origin: Origin { epoch: 2, ..ORIGIN },
            position: None,
        };
        assert_eq!(
            interval(foreign, cursor(None)),
            Err(RecountError::ForeignEpoch)
        );
    }

    #[test]
    fn signed_recount_adds_or_subtracts_per_organization_and_lane() {
        let processed = [row(1, 1, 1_000), row(1, 2, 50), row(2, 1, 10)];
        let sums = [row(1, 1, 200), row(3, 2, 7)];
        let add = Interval::Add {
            lower: None,
            upper: Position { txid: 9, seq: 9 },
        };
        assert_eq!(
            combine(&processed, add, &sums),
            Ok(vec![
                row(1, 1, 1_200),
                row(1, 2, 50),
                row(2, 1, 10),
                row(3, 2, 7)
            ])
        );
        let subtract = Interval::Subtract {
            lower: None,
            upper: Position { txid: 9, seq: 9 },
        };
        assert_eq!(
            combine(&processed, subtract, &[row(1, 1, 1_000), row(2, 1, 4)]),
            Ok(vec![row(1, 1, 0), row(1, 2, 50), row(2, 1, 6)])
        );
        assert_eq!(
            combine(&processed, Interval::Empty, &sums).map(|r| r.len()),
            Ok(3)
        );
    }

    #[test]
    fn negative_overflow_and_unknown_lanes_are_refused() {
        let subtract = Interval::Subtract {
            lower: None,
            upper: Position { txid: 9, seq: 9 },
        };
        assert_eq!(
            combine(&[row(1, 1, 5)], subtract, &[row(1, 1, 6)]),
            Err(RecountError::Negative)
        );
        assert_eq!(
            combine(&[], subtract, &[row(1, 2, 1)]),
            Err(RecountError::Negative)
        );
        let add = Interval::Add {
            lower: None,
            upper: Position { txid: 9, seq: 9 },
        };
        assert_eq!(
            combine(&[row(1, 1, i64::MAX)], add, &[row(1, 1, 1)]),
            Err(RecountError::Overflow)
        );
        assert_eq!(
            combine(&[row(1, 1, i64::MIN)], subtract, &[row(1, 1, 1)]),
            Err(RecountError::Overflow)
        );
        assert_eq!(
            combine(&[row(1, 3, 1)], add, &[]),
            Err(RecountError::UnknownLane)
        );
    }
}

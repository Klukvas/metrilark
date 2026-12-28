//! Accounting lane of a journal row (ADR-0001 §9, model К-9; ADR-0004 п. 6, 7
//! and its amendment of 2026-12-28).
//!
//! Lane 1 is the main stream (production), lane 2 the side stream (staging).
//! Admission refuses a request before it knows the bill class of its events,
//! so the environment alone decides: a row is counted in the lane whose budget
//! let it in. The SQL expression, [`Lane::of`] and `lane_for` of worker 3-02
//! are one rule.

/// `env_kind` of `journal.event`: 1 production, 2 staging.
pub const ENV_KIND_PRODUCTION: i16 = 1;

/// The lane as one SQL expression over an unqualified `env_kind` (NOT NULL).
/// Every sampler statement that derives a lane contains exactly this text
/// (checked by a unit test of `sql.rs`).
pub const LANE_SQL: &str = "CASE WHEN env_kind = 1 THEN 1::smallint ELSE 2::smallint END";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Lane {
    /// Production, whatever the bill class.
    Main,
    /// Staging: the side pool of К-9.
    Side,
}

impl Lane {
    /// The Rust twin of [`LANE_SQL`]: any value other than production is the
    /// side lane, so an unexpected code never lands in lane 1.
    pub const fn of(env_kind: i16) -> Self {
        if env_kind == ENV_KIND_PRODUCTION {
            Self::Main
        } else {
            Self::Side
        }
    }

    /// The `smallint` code of `org_accepted_bytes.lane` / `org_processed_bytes.lane`.
    pub const fn code(self) -> i16 {
        match self {
            Self::Main => 1,
            Self::Side => 2,
        }
    }

    pub const fn from_code(code: i16) -> Option<Self> {
        match code {
            1 => Some(Self::Main),
            2 => Some(Self::Side),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{LANE_SQL, Lane};

    #[test]
    fn the_environment_alone_decides_the_lane() {
        assert_eq!(Lane::of(1), Lane::Main);
        assert_eq!(Lane::of(2), Lane::Side);
        assert_eq!(Lane::of(0), Lane::Side, "unknown codes fall to the side");
    }

    #[test]
    fn codes_round_trip_and_the_sql_names_the_same_rule() {
        for lane in [Lane::Main, Lane::Side] {
            assert_eq!(Lane::from_code(lane.code()), Some(lane));
        }
        assert_eq!(Lane::from_code(0), None);
        assert_eq!(Lane::from_code(3), None);
        assert!(LANE_SQL.contains("env_kind = 1 THEN 1"));
        assert!(LANE_SQL.ends_with("ELSE 2::smallint END"));
        assert!(!LANE_SQL.contains("bill_class"));
    }
}

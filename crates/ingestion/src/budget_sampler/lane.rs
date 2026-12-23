//! Accounting lane of a journal row (ADR-0001 §9, model К-9; ADR-0004 п. 6, 7).
//!
//! Lane 1 is the main stream (production and not diagnostic), lane 2 the side
//! stream (staging or diagnostic). The SQL expression and [`Lane::of`] are the
//! one definition shared by the sampler, the snapshot reader and worker 3-02.

/// `env_kind` of `journal.event`: 1 production, 2 staging.
pub const ENV_KIND_PRODUCTION: i16 = 1;
/// `bill_class` of `journal.event`: 3 diagnostic.
pub const BILL_CLASS_DIAGNOSTIC: i16 = 3;

/// The lane as one SQL expression over unqualified `env_kind` and
/// `bill_class` (both NOT NULL). Every sampler statement that derives a lane
/// contains exactly this text (checked by a unit test of `sql.rs`).
pub const LANE_SQL: &str =
    "CASE WHEN env_kind = 1 AND bill_class <> 3 THEN 1::smallint ELSE 2::smallint END";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Lane {
    /// Production and not diagnostic.
    Main,
    /// Staging or diagnostic: the side pool of К-9.
    Side,
}

impl Lane {
    /// The Rust twin of [`LANE_SQL`]: any value other than (production, not
    /// diagnostic) is the side lane, so an unexpected code never lands in lane 1.
    pub const fn of(env_kind: i16, bill_class: i16) -> Self {
        if env_kind == ENV_KIND_PRODUCTION && bill_class != BILL_CLASS_DIAGNOSTIC {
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
    fn lane_matrix_matches_the_definition() {
        // (env_kind, bill_class) over every value the CHECK constraints allow.
        let expected = [
            ((1, 1), Lane::Main),
            ((1, 2), Lane::Main),
            ((1, 3), Lane::Side),
            ((2, 1), Lane::Side),
            ((2, 2), Lane::Side),
            ((2, 3), Lane::Side),
        ];
        for ((env_kind, bill_class), lane) in expected {
            assert_eq!(
                Lane::of(env_kind, bill_class),
                lane,
                "{env_kind}/{bill_class}"
            );
        }
        assert_eq!(
            Lane::of(0, 1),
            Lane::Side,
            "unknown codes fall to the side lane"
        );
    }

    #[test]
    fn codes_round_trip_and_the_sql_names_the_same_rule() {
        for lane in [Lane::Main, Lane::Side] {
            assert_eq!(Lane::from_code(lane.code()), Some(lane));
        }
        assert_eq!(Lane::from_code(0), None);
        assert_eq!(Lane::from_code(3), None);
        assert!(LANE_SQL.contains("env_kind = 1 AND bill_class <> 3 THEN 1"));
        assert!(LANE_SQL.ends_with("ELSE 2::smallint END"));
    }
}

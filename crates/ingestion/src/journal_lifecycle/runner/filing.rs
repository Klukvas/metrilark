//! Where an unfinished round waits between passes: with work left on the
//! primary (`open`) or only for the standby (`awaiting_standby`). The moves
//! are pure, so an hour is always in exactly one set or in none, also when
//! its position could not be read.
use chrono::{DateTime, Utc};
use std::collections::{BTreeMap, BTreeSet};

/// The set an hour is filed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Absent,
    Open,
    AwaitingStandby,
}

/// What a pass learned about a round it drove (or found after a restart).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    Finished,
    /// The manifest could not be read: nothing new is known.
    Unread,
    /// The captured deadline travels with the hour: deadlines are never
    /// renewed, so a pass can judge the confirmation without a read.
    StandbyOnly {
        standby_end: DateTime<Utc>,
    },
    PrimaryWork,
}

/// An unread position keeps the hour where it was; an hour never seen
/// before goes to `open`, so a failed read cannot lose a captured round.
pub fn next_place(current: Place, position: Position) -> Place {
    match (position, current) {
        (Position::Finished, _) => Place::Absent,
        (Position::Unread, Place::Absent) | (Position::PrimaryWork, _) => Place::Open,
        (Position::Unread, kept) => kept,
        (Position::StandbyOnly { .. }, _) => Place::AwaitingStandby,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filing {
    open: BTreeSet<DateTime<Utc>>,
    /// Hour -> its `standby_end`.
    awaiting_standby: BTreeMap<DateTime<Utc>, DateTime<Utc>>,
}

impl Filing {
    pub fn place(&self, hour: DateTime<Utc>) -> Place {
        if self.open.contains(&hour) {
            Place::Open
        } else if self.awaiting_standby.contains_key(&hour) {
            Place::AwaitingStandby
        } else {
            Place::Absent
        }
    }

    /// The filing after `position` of `hour` is known.
    #[must_use]
    pub fn filed(mut self, hour: DateTime<Utc>, position: Position) -> Self {
        let place = next_place(self.place(hour), position);
        self.open.remove(&hour);
        let kept_end = self.awaiting_standby.remove(&hour);
        let standby_end = match position {
            Position::StandbyOnly { standby_end } => Some(standby_end),
            _ => kept_end,
        };
        match (place, standby_end) {
            (Place::Open, _) => {
                self.open.insert(hour);
            }
            (Place::AwaitingStandby, Some(end)) => {
                self.awaiting_standby.insert(hour, end);
            }
            (Place::AwaitingStandby, None) | (Place::Absent, _) => {}
        }
        self
    }

    /// Rounds with work left on the primary, oldest first.
    pub fn open(&self) -> Vec<DateTime<Utc>> {
        self.open.iter().copied().collect()
    }

    /// Rounds waiting only for the standby with their `standby_end`, oldest first.
    pub fn awaiting_standby(&self) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
        self.awaiting_standby
            .iter()
            .map(|(hour, end)| (*hour, *end))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLACES: [Place; 3] = [Place::Absent, Place::Open, Place::AwaitingStandby];
    fn positions() -> [Position; 4] {
        [
            Position::Finished,
            Position::Unread,
            Position::StandbyOnly {
                standby_end: hour(5),
            },
            Position::PrimaryWork,
        ]
    }

    fn hour(offset: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_763_366_400 + offset * 3600, 0).expect("hour")
    }

    fn filing_with(at: DateTime<Utc>, place: Place) -> Filing {
        let position = match place {
            Place::Absent => Position::Finished,
            Place::Open => Position::PrimaryWork,
            Place::AwaitingStandby => Position::StandbyOnly {
                standby_end: hour(1),
            },
        };
        Filing::default()
            .filed(hour(-1), Position::PrimaryWork)
            .filed(
                hour(-2),
                Position::StandbyOnly {
                    standby_end: hour(-1),
                },
            )
            .filed(at, position)
    }

    fn in_both(filing: &Filing, at: DateTime<Utc>) -> bool {
        filing.open.contains(&at) && filing.awaiting_standby.contains_key(&at)
    }

    #[test]
    fn every_move_files_the_hour_in_at_most_one_set() {
        let at = hour(0);
        for current in PLACES {
            for position in positions() {
                let before = filing_with(at, current);
                assert_eq!(before.place(at), current);
                let after = before.filed(at, position);
                assert!(!in_both(&after, at), "{current:?} {position:?}");
                assert_eq!(after.place(at), next_place(current, position));
                // Other hours never move.
                assert_eq!(after.place(hour(-1)), Place::Open);
                assert_eq!(after.place(hour(-2)), Place::AwaitingStandby);
            }
        }
    }

    #[test]
    fn an_unread_position_keeps_the_hour_where_it_was() {
        assert_eq!(next_place(Place::Open, Position::Unread), Place::Open);
        assert_eq!(
            next_place(Place::AwaitingStandby, Position::Unread),
            Place::AwaitingStandby
        );
        assert_eq!(next_place(Place::Absent, Position::Unread), Place::Open);
        // The deadline of a waiting hour survives an unread position.
        let kept = filing_with(hour(0), Place::AwaitingStandby).filed(hour(0), Position::Unread);
        assert!(kept.awaiting_standby().contains(&(hour(0), hour(1))));
    }

    #[test]
    fn known_positions_decide_the_place() {
        for current in PLACES {
            assert_eq!(next_place(current, Position::Finished), Place::Absent);
            assert_eq!(next_place(current, Position::PrimaryWork), Place::Open);
            let standby_only = Position::StandbyOnly {
                standby_end: hour(5),
            };
            assert_eq!(next_place(current, standby_only), Place::AwaitingStandby);
            let filed = filing_with(hour(0), current).filed(hour(0), standby_only);
            assert!(filed.awaiting_standby().contains(&(hour(0), hour(5))));
        }
    }
}

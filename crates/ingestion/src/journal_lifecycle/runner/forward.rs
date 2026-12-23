//! Forward catalog work shared by full and forward-only scheduling.
use super::{Catalog, FORWARD_PER_TICK, Lifecycle, LifecycleError, PARENTS, TickReport};
use crate::journal_lifecycle::schedule::{MARGIN_SIGNAL_H, PRECREATE_H};
use crate::journal_lifecycle::{LifecycleEvent, schedule, sql};
use chrono::{DateTime, Duration as Span, Utc};
use std::collections::{BTreeMap, BTreeSet};

/// What one forward creation did.
enum Created {
    New,
    /// A concurrent creator committed the same leaf first.
    Concurrent,
    /// The parent is held (a DETACH CONCURRENTLY); retried next pass.
    Held,
}

#[derive(Debug, PartialEq, Eq)]
enum Contention {
    /// The same name created at the same instant: the leaf exists now, and
    /// `lifecycle_create_leaf` checks its shape on the second call.
    SameLeaf,
    /// The parent's lock was not granted within `lock_timeout`.
    ParentHeld,
    None,
}

fn contention(sqlstate: Option<&str>) -> Contention {
    match sqlstate {
        Some("42P07" | "23505") => Contention::SameLeaf,
        Some("55P03" | "40P01") => Contention::ParentHeld,
        _ => Contention::None,
    }
}

impl Lifecycle {
    /// Bounded forward work: missing hours of `[floor(now), floor(now)+72h)`
    /// for all three parents, nearest hour first, at most `limit` leaves.
    /// Cleanup runs beside the lifecycle and also creates event leaves and
    /// detaches old ones: a leaf the cleanup created at the same instant is
    /// taken as it is, and a parent its DETACH holds is left for the next
    /// pass (a `StepFailed` event, not an error of the pass: the margin is
    /// days, the DETACH minutes).
    pub async fn precreate(
        &mut self,
        now: DateTime<Utc>,
        catalog: &Catalog,
        limit: usize,
    ) -> Result<usize, LifecycleError> {
        let start = schedule::floor_hour(now);
        let present: BTreeMap<&str, BTreeSet<DateTime<Utc>>> =
            PARENTS.iter().map(|p| (*p, catalog.hours(p))).collect();
        let mut held = BTreeSet::new();
        let mut created = 0;
        for offset in 0..PRECREATE_H {
            let hour = start + Span::hours(offset);
            for parent in PARENTS {
                if created >= limit {
                    return Ok(created);
                }
                if held.contains(parent)
                    || present
                        .get(parent)
                        .is_some_and(|hours| hours.contains(&hour))
                {
                    continue;
                }
                match self.create_forward(parent, hour).await? {
                    Created::New => created += 1,
                    Created::Concurrent => {}
                    Created::Held => {
                        held.insert(parent);
                    }
                }
            }
        }
        Ok(created)
    }

    async fn create_forward(
        &mut self,
        parent: &'static str,
        hour: DateTime<Utc>,
    ) -> Result<Created, LifecycleError> {
        let error = match sql::create_leaf(&self.pools.primary, parent, hour).await {
            Ok(_) => {
                self.emit(LifecycleEvent::LeafCreated {
                    parent,
                    hour_us: hour.timestamp_micros(),
                });
                return Ok(Created::New);
            }
            Err(error) => error,
        };
        let state = sql::sqlstate(&error);
        match contention(state.as_deref()) {
            Contention::SameLeaf => {
                sql::create_leaf(&self.pools.primary, parent, hour)
                    .await
                    .map_err(LifecycleError::sql("create_leaf"))?;
                Ok(Created::Concurrent)
            }
            Contention::ParentHeld => {
                self.emit(LifecycleEvent::StepFailed {
                    step: "create_leaf",
                    sqlstate: state,
                });
                Ok(Created::Held)
            }
            Contention::None => Err(LifecycleError::sql("create_leaf")(error)),
        }
    }

    /// Parents whose forward margin is below 48 h.
    pub fn margin_low(&mut self, now: DateTime<Utc>, catalog: &Catalog) -> Vec<&'static str> {
        let mut low = Vec::new();
        for parent in PARENTS {
            let margin = catalog
                .hours(parent)
                .last()
                .map_or(Span::zero(), |last| *last + Span::hours(1) - now);
            if margin < Span::hours(MARGIN_SIGNAL_H) {
                self.emit(LifecycleEvent::PartitionMarginLow {
                    parent,
                    margin_minutes: margin.num_minutes(),
                });
                low.push(parent);
            }
        }
        low
    }

    /// Event hours of due pairs (event keytable leaves), oldest first.
    pub(super) fn due_hours(now: DateTime<Utc>, catalog: &Catalog) -> BTreeSet<DateTime<Utc>> {
        catalog
            .leaves
            .iter()
            .filter(|leaf| leaf.parent == "dedup_event_key" && schedule::is_due(now, leaf.hour))
            .map(|leaf| leaf.hour)
            .collect()
    }

    /// The nearest due after `after` among the catalog's pairs and `extra`.
    pub(super) fn next_due(
        after: DateTime<Utc>,
        catalog: &Catalog,
        extra: Option<DateTime<Utc>>,
    ) -> Option<DateTime<Utc>> {
        catalog
            .leaves
            .iter()
            .filter(|leaf| leaf.parent == "dedup_event_key")
            .map(|leaf| schedule::due(leaf.hour))
            .chain(extra)
            .filter(|due| *due > after)
            .min()
    }

    /// Forward DDL only: never touches round state or privacy admission.
    pub async fn tick_forward_only(&mut self) -> Result<TickReport, LifecycleError> {
        self.ensure_leader().await?;
        let meta = sql::meta(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("meta"))?;
        if !meta.active {
            return Err(LifecycleError::NotActive);
        }
        let catalog = self.discover_with_sealing(false).await?;
        let due_pairs =
            i64::try_from(Self::due_hours(meta.now, &catalog).len()).unwrap_or(i64::MAX);
        if self.rounds_disabled_due != Some(due_pairs) {
            self.emit(LifecycleEvent::RoundsDisabled { due_pairs });
            self.rounds_disabled_due = Some(due_pairs);
        }
        let created = self.precreate(meta.now, &catalog, FORWARD_PER_TICK).await?;
        let catalog = self.discover_with_sealing(false).await?;
        Ok(TickReport {
            created,
            margin_low: self.margin_low(meta.now, &catalog),
            ..TickReport::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Contention, contention};
    use crate::journal_lifecycle::schedule;
    use crate::journal_lifecycle::{Catalog, Leaf, Lifecycle, LifecycleTimings};
    use chrono::{DateTime, Duration as Span, Utc};

    fn hour(offset: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_763_366_400 + offset * 3600, 0).expect("hour")
    }

    /// Pairs of the event hours `offsets` (a business leaf beside each, which
    /// never counts on its own).
    fn catalog(offsets: &[i64]) -> Catalog {
        let leaves = offsets
            .iter()
            .flat_map(|offset| {
                ["dedup_event_key", "dedup_business_key"].map(|parent| Leaf {
                    parent,
                    oid: *offset,
                    hour: hour(*offset),
                    pending: false,
                })
            })
            .collect();
        Catalog {
            leaves,
            foreign: Vec::new(),
        }
    }

    #[test]
    fn a_pair_maturing_after_the_pass_began_is_the_nearest_due() {
        let timings = LifecycleTimings::PRODUCTION;
        let due = schedule::due(hour(0));
        let pass_start = due - Span::seconds(1);
        let now = due + Span::seconds(2);
        let nearest = Lifecycle::next_due(pass_start, &catalog(&[-1, 0, 1]), None);
        assert_eq!(nearest, Some(due));
        assert!(!schedule::forward_allowed(now, nearest, &timings));
        let standby_end = now + Span::seconds(30);
        assert!(!schedule::confirmation_allowed(
            now,
            nearest,
            standby_end,
            &timings
        ));
    }

    #[test]
    fn a_pair_due_by_the_pass_start_is_not_the_nearest_due() {
        let pass_start = schedule::due(hour(0));
        assert_eq!(
            Lifecycle::next_due(pass_start, &catalog(&[-1, 0, 1]), None),
            Some(schedule::due(hour(1)))
        );
        assert_eq!(Lifecycle::next_due(pass_start, &catalog(&[0]), None), None);
    }

    #[test]
    fn an_extra_due_passes_the_same_bound() {
        let pass_start = schedule::due(hour(0));
        let pairs = catalog(&[0, 2]);
        let catalog_due = Some(schedule::due(hour(2)));
        let nearer = pass_start + Span::seconds(1);
        assert_eq!(
            Lifecycle::next_due(pass_start, &pairs, Some(nearer)),
            Some(nearer)
        );
        assert_eq!(
            Lifecycle::next_due(pass_start, &pairs, Some(pass_start)),
            catalog_due
        );
        let later = schedule::due(hour(3));
        assert_eq!(
            Lifecycle::next_due(pass_start, &pairs, Some(later)),
            catalog_due
        );
    }

    /// 2-33: forward creation beside the cleanup: a duplicate name or key is
    /// the same leaf created concurrently, a lock not granted is a parent the
    /// cleanup's DETACH holds; anything else stays an error.
    #[test]
    fn forward_creation_tells_contention_from_failure() {
        assert_eq!(contention(Some("42P07")), Contention::SameLeaf);
        assert_eq!(contention(Some("23505")), Contention::SameLeaf);
        assert_eq!(contention(Some("55P03")), Contention::ParentHeld);
        assert_eq!(contention(Some("40P01")), Contention::ParentHeld);
        assert_eq!(contention(Some("MR004")), Contention::None);
        assert_eq!(contention(Some("42501")), Contention::None);
        assert_eq!(contention(None), Contention::None);
    }
}

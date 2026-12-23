//! Which frozen days check 9 compares. A digest is left out where the
//! restored ClickHouse legitimately no longer matches it: below the
//! project's `agg_floor_date` retention dropped `agg_day`, and the registry
//! pass of `ch restore` deleted every row of a project or organization entry,
//! while the PostgreSQL copy can predate that deletion. A property key entry
//! deletes only the key's `agg_dim_daily` rows: its project's days are still
//! sampled, their totals compared and only the dimension hash left out.
//!
//! Of the rest, the 10 rows with the lowest seeded hash are kept, the seed
//! being the restore's start: a rerun checks the same days, and only those
//! ten are ever held in memory.
use super::frozen_days::FROZEN_DAYS;
use crate::restore::cp_restore::{ProjectFloors, StoredDigest};
use chrono::NaiveDate;
use metrilark_processing::registry::RegistrySnapshot;
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use uuid::Uuid;

/// The projects and floors that rule digest rows out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrozenExclusions {
    /// Projects of project and organization entries, and which kind.
    pub registry: BTreeMap<Uuid, &'static str>,
    /// Projects with only property key entries: totals still compare.
    pub property_keys: BTreeSet<Uuid>,
    pub agg_floors: HashMap<Uuid, NaiveDate>,
}

impl FrozenExclusions {
    /// `organization_projects`: `(project, organization)` of the control
    /// plane's projects of the registry's organizations.
    pub fn new(
        registry: &RegistrySnapshot,
        organization_projects: &[(Uuid, Uuid)],
        floors: &[ProjectFloors],
    ) -> Self {
        let mut named = BTreeMap::new();
        for (project, organization) in organization_projects {
            if registry.organizations.contains(organization) {
                named.insert(*project, "organization_entry");
            }
        }
        for project in registry.projects.keys() {
            named.insert(*project, "project_entry");
        }
        let agg_floors = floors
            .iter()
            .filter_map(|floor| floor.agg.map(|agg| (floor.project_id, agg)))
            .collect();
        let property_keys = registry
            .deleted_keys
            .keys()
            .filter(|project| !named.contains_key(*project))
            .copied()
            .collect();
        Self {
            registry: named,
            property_keys,
            agg_floors,
        }
    }

    /// Why a sampled day's dimension hash is not compared, if it is not.
    pub fn dim_hash_skip(&self, project: Uuid) -> Option<&'static str> {
        self.property_keys
            .contains(&project)
            .then_some("skipped_property_key_entry")
    }
}

/// The rows left out, by registry project, and the count below a floor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrozenSkips {
    /// project → (entry kind, digest rows left out).
    pub registry: BTreeMap<Uuid, (&'static str, u64)>,
    pub below_agg_floor: u64,
}

impl FrozenSkips {
    pub fn to_json(&self) -> Value {
        let registry: Vec<Value> = self
            .registry
            .iter()
            .map(|(project, (reason, days))| {
                json!({"project": project, "reason": reason, "days": days})
            })
            .collect();
        json!({"registry": registry, "below_agg_floor": self.below_agg_floor})
    }
}

/// The running choice over the pages of `frozen_day_digest`.
#[derive(Debug)]
pub struct FrozenSample<'a> {
    seed: &'a str,
    exclusions: &'a FrozenExclusions,
    chosen: Vec<(Vec<u8>, StoredDigest)>,
    skips: FrozenSkips,
}

impl<'a> FrozenSample<'a> {
    pub fn new(seed: &'a str, exclusions: &'a FrozenExclusions) -> Self {
        Self {
            seed,
            exclusions,
            chosen: Vec::new(),
            skips: FrozenSkips::default(),
        }
    }

    pub fn visit(&mut self, page: Vec<StoredDigest>) {
        for row in page {
            if let Some(reason) = self.exclusions.registry.get(&row.project_id) {
                self.skips
                    .registry
                    .entry(row.project_id)
                    .or_insert((reason, 0))
                    .1 += 1;
            } else if self
                .exclusions
                .agg_floors
                .get(&row.project_id)
                .is_some_and(|floor| row.analytic_date < *floor)
            {
                self.skips.below_agg_floor += 1;
            } else {
                self.chosen.push((rank(self.seed, &row), row));
            }
        }
        self.chosen.sort_by(|left, right| left.0.cmp(&right.0));
        self.chosen.truncate(FROZEN_DAYS);
    }

    pub fn finish(self) -> (Vec<StoredDigest>, FrozenSkips) {
        let chosen = self.chosen.into_iter().map(|(_, row)| row).collect();
        (chosen, self.skips)
    }
}

/// The seeded order: sha256 over the seed and the row's key.
fn rank(seed: &str, stored: &StoredDigest) -> Vec<u8> {
    let mut input = seed.as_bytes().to_vec();
    input.extend_from_slice(stored.project_id.as_bytes());
    input.extend_from_slice(stored.environment_id.as_bytes());
    input.extend_from_slice(stored.analytic_date.to_string().as_bytes());
    digest(&SHA256, &input).as_ref().to_vec()
}

//! Pure planning for registry upserts (limit 100 excl. deleted, flags).

use super::flags::{
    EVENT_NAMES_DAILY_LIMIT, EXCLUDED_CARDINALITY, HIGH_CARDINALITY, LIVE_KEY_LIMIT,
    PROBABLE_ID_CARDINALITY, is_id_like_name,
};
use chrono::NaiveDate;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAdmission {
    Allowed,
    AutoDenied,
}

/// Admit a brand-new live key given how many live keys already exist.
pub fn admit_new_key(live_before: usize) -> KeyAdmission {
    if live_before >= LIVE_KEY_LIMIT {
        KeyAdmission::AutoDenied
    } else {
        KeyAdmission::Allowed
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingPropertyKey {
    pub project_id: Uuid,
    pub key: String,
    pub status: String,
    /// Current `probable_identifier` in PG (false→true drives the mail hook).
    pub probable_identifier: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedPropertyKey {
    pub project_id: Uuid,
    pub key: String,
    pub events_7d: i64,
    pub max_daily_cardinality: i64,
    pub first_seen_on: NaiveDate,
    pub last_seen_on: NaiveDate,
    pub redacted_values_7d: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyKeyPlan {
    pub project_id: Uuid,
    pub key: String,
    pub status: String,
    pub events_7d: i64,
    pub max_daily_cardinality: i64,
    pub probable_identifier: bool,
    pub high_cardinality: bool,
    pub redacted_values_7d: i64,
    pub first_seen_on: NaiveDate,
    pub last_seen_on: NaiveDate,
    /// True when this pass first introduced `auto_denied` for a new key.
    pub newly_auto_denied: bool,
    /// True when `probable_identifier` flipped false→true this pass.
    pub newly_probable_identifier: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedEventName {
    pub project_id: Uuid,
    pub name: String,
    pub events_7d: i64,
    pub source_class: String,
    pub first_seen_on: NaiveDate,
    pub last_seen_on: NaiveDate,
    /// Distinct names seen for this project on `last_seen_on` (for >500 flag).
    pub names_on_last_day: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventNamePlan {
    pub project_id: Uuid,
    pub name: String,
    pub events_7d: i64,
    pub source_class: String,
    pub first_seen_on: NaiveDate,
    pub last_seen_on: NaiveDate,
    pub probable_identifier: bool,
    pub over_daily_limit: bool,
    pub newly_probable_identifier: bool,
    pub newly_over_daily_limit: bool,
}

/// Held property keys from `registry_hold` — never treated as deletion.
#[derive(Debug, Clone, Default)]
pub struct HoldSet {
    pub property_keys: HashSet<(Uuid, String)>,
}

impl HoldSet {
    pub fn holds_key(&self, project_id: Uuid, key: &str) -> bool {
        self.property_keys.contains(&(project_id, key.to_owned()))
    }
}

/// Plan property-key upserts. Rows with `status = deleted` are never rewritten.
///
/// `holds` is accepted so callers prove they loaded `registry_hold`; a held key
/// is still planned for write (ADR hold after restore — no write filter).
pub fn plan_property_keys(
    existing: &[ExistingPropertyKey],
    observed: &[ObservedPropertyKey],
    holds: &HoldSet,
) -> Vec<PropertyKeyPlan> {
    let _ = holds; // hold must not filter writes; kept for API clarity / tests.
    let mut by_project: HashMap<Uuid, HashMap<String, &ExistingPropertyKey>> = HashMap::new();
    let mut live: HashMap<Uuid, usize> = HashMap::new();
    let mut deleted: HashMap<Uuid, BTreeSet<String>> = HashMap::new();
    for row in existing {
        by_project
            .entry(row.project_id)
            .or_default()
            .insert(row.key.clone(), row);
        if row.status == "deleted" {
            deleted
                .entry(row.project_id)
                .or_default()
                .insert(row.key.clone());
        } else {
            *live.entry(row.project_id).or_default() += 1;
        }
    }

    let mut observed_sorted = observed.to_vec();
    observed_sorted
        .sort_by(|a, b| (a.project_id, a.key.as_str()).cmp(&(b.project_id, b.key.as_str())));

    let mut out = Vec::with_capacity(observed_sorted.len());
    for obs in observed_sorted {
        if deleted
            .get(&obs.project_id)
            .is_some_and(|set| set.contains(&obs.key))
        {
            continue;
        }
        let probable =
            obs.max_daily_cardinality >= PROBABLE_ID_CARDINALITY || is_id_like_name(&obs.key);
        let high = obs.max_daily_cardinality >= HIGH_CARDINALITY;
        // "More than 100 000" (ADR-0005 §11), same `>` as metrics PROP_SKIP_CARDINALITY.
        let over_exclude = obs.max_daily_cardinality > EXCLUDED_CARDINALITY;
        if let Some(ex) = by_project
            .get(&obs.project_id)
            .and_then(|m| m.get(&obs.key))
        {
            // Manual `denied` and tombstone `deleted` (skipped above) stay put.
            // Falling back under the threshold leaves `excluded` (ADR/data-model
            // silent — report Q).
            let status = if over_exclude && ex.status != "denied" {
                "excluded".to_owned()
            } else {
                ex.status.clone()
            };
            out.push(PropertyKeyPlan {
                project_id: obs.project_id,
                key: obs.key,
                status,
                events_7d: obs.events_7d,
                max_daily_cardinality: obs.max_daily_cardinality,
                probable_identifier: probable,
                high_cardinality: high,
                redacted_values_7d: obs.redacted_values_7d,
                first_seen_on: obs.first_seen_on,
                last_seen_on: obs.last_seen_on,
                newly_auto_denied: false,
                newly_probable_identifier: probable && !ex.probable_identifier,
            });
        } else {
            let live_before = *live.get(&obs.project_id).unwrap_or(&0);
            let admission = admit_new_key(live_before);
            let (status, newly_auto_denied) = if over_exclude {
                ("excluded".to_owned(), false)
            } else {
                match admission {
                    KeyAdmission::Allowed => ("allowed".to_owned(), false),
                    KeyAdmission::AutoDenied => ("auto_denied".to_owned(), true),
                }
            };
            *live.entry(obs.project_id).or_default() += 1;
            out.push(PropertyKeyPlan {
                project_id: obs.project_id,
                key: obs.key,
                status,
                events_7d: obs.events_7d,
                max_daily_cardinality: obs.max_daily_cardinality,
                probable_identifier: probable,
                high_cardinality: high,
                redacted_values_7d: obs.redacted_values_7d,
                first_seen_on: obs.first_seen_on,
                last_seen_on: obs.last_seen_on,
                newly_auto_denied,
                newly_probable_identifier: probable,
            });
        }
    }
    out
}

/// Days in the registry's `events_7d` window, the pass day included.
pub const REGISTRY_WINDOW_DAYS: i64 = 7;

/// First day of the `events_7d` window ending on `today`. A name whose
/// `last_seen_on` is earlier had no events in the window.
pub fn registry_window_start(today: NaiveDate) -> NaiveDate {
    today - chrono::Duration::days(REGISTRY_WINDOW_DAYS - 1)
}

/// Plan event-name upserts. Hold never applies to event names.
pub fn plan_event_names(
    existing_flags: &BTreeMap<(Uuid, String), (bool, bool)>,
    observed: &[ObservedEventName],
) -> Vec<EventNamePlan> {
    let mut observed_sorted = observed.to_vec();
    observed_sorted
        .sort_by(|a, b| (a.project_id, a.name.as_str()).cmp(&(b.project_id, b.name.as_str())));
    let mut out = Vec::with_capacity(observed_sorted.len());
    for obs in observed_sorted {
        let probable = is_id_like_name(&obs.name);
        let over = obs.names_on_last_day > EVENT_NAMES_DAILY_LIMIT;
        let (prev_probable, prev_over) = existing_flags
            .get(&(obs.project_id, obs.name.clone()))
            .copied()
            .unwrap_or((false, false));
        out.push(EventNamePlan {
            project_id: obs.project_id,
            name: obs.name,
            events_7d: obs.events_7d,
            source_class: obs.source_class,
            first_seen_on: obs.first_seen_on,
            last_seen_on: obs.last_seen_on,
            probable_identifier: probable,
            over_daily_limit: over,
            newly_probable_identifier: probable && !prev_probable,
            newly_over_daily_limit: over && !prev_over,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::flags::{EXCLUDED_CARDINALITY, HIGH_CARDINALITY};
    use super::*;
    use chrono::NaiveDate;

    fn day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
    }

    #[test]
    fn window_start_keeps_seven_days_including_today() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        let start = registry_window_start(today);
        assert_eq!(start, day());
        assert_eq!((today - start).num_days() + 1, REGISTRY_WINDOW_DAYS);
    }

    fn obs(project: u128, key: &str) -> ObservedPropertyKey {
        ObservedPropertyKey {
            project_id: Uuid::from_u128(project),
            key: key.into(),
            events_7d: 1,
            max_daily_cardinality: 1,
            first_seen_on: day(),
            last_seen_on: day(),
            redacted_values_7d: 0,
        }
    }

    fn existing(project: u128, key: &str, status: &str, probable: bool) -> ExistingPropertyKey {
        ExistingPropertyKey {
            project_id: Uuid::from_u128(project),
            key: key.into(),
            status: status.into(),
            probable_identifier: probable,
        }
    }

    #[test]
    fn hundred_first_live_with_deleted_is_auto_denied() {
        let mut rows = Vec::new();
        for i in 0..100 {
            rows.push(existing(1, &format!("k{i}"), "allowed", false));
        }
        for i in 0..7 {
            rows.push(existing(1, &format!("deleted{i}"), "deleted", false));
        }
        let planned = plan_property_keys(&rows, &[obs(1, "new")], &HoldSet::default());
        assert_eq!(planned.len(), 1);
        assert_eq!(planned[0].status, "auto_denied");
        assert!(planned[0].newly_auto_denied);
    }

    #[test]
    fn under_limit_with_deleted_accepts_new() {
        let mut rows = Vec::new();
        for i in 0..99 {
            rows.push(existing(1, &format!("k{i}"), "allowed", false));
        }
        for i in 0..20 {
            rows.push(existing(1, &format!("gone{i}"), "deleted", false));
        }
        let planned = plan_property_keys(&rows, &[obs(1, "fresh")], &HoldSet::default());
        assert_eq!(planned[0].status, "allowed");
        assert!(!planned[0].newly_auto_denied);
    }

    #[test]
    fn upsert_skips_deleted_rows() {
        let rows = vec![existing(1, "secret", "deleted", false)];
        let planned = plan_property_keys(&rows, &[obs(1, "secret")], &HoldSet::default());
        assert!(planned.is_empty());
    }

    #[test]
    fn second_pass_same_id_like_key_does_not_rehook() {
        let id_like = "550e8400-e29b-41d4-a716-446655440000";
        let first = plan_property_keys(&[], &[obs(1, id_like)], &HoldSet::default());
        assert!(first[0].probable_identifier);
        assert!(first[0].newly_probable_identifier);

        let second = plan_property_keys(
            &[existing(1, id_like, "allowed", true)],
            &[obs(1, id_like)],
            &HoldSet::default(),
        );
        assert!(second[0].probable_identifier);
        assert!(!second[0].newly_probable_identifier);
    }

    #[test]
    fn second_pass_auto_denied_does_not_rehook() {
        let rows: Vec<_> = (0..100)
            .map(|i| existing(1, &format!("k{i}"), "allowed", false))
            .collect();
        let first = plan_property_keys(&rows, &[obs(1, "overflow")], &HoldSet::default());
        assert!(first[0].newly_auto_denied);
        let mut after = rows;
        after.push(existing(1, "overflow", "auto_denied", false));
        let second = plan_property_keys(&after, &[obs(1, "overflow")], &HoldSet::default());
        assert!(!second[0].newly_auto_denied);
    }

    #[test]
    fn hold_does_not_block_property_key_plan() {
        let mut holds = HoldSet::default();
        holds
            .property_keys
            .insert((Uuid::from_u128(1), "held".into()));
        let planned = plan_property_keys(&[], &[obs(1, "held")], &holds);
        assert_eq!(planned.len(), 1);
        assert_eq!(planned[0].status, "allowed");
        assert!(holds.holds_key(Uuid::from_u128(1), "held"));
    }

    fn obs_card(project: u128, key: &str, card: i64) -> ObservedPropertyKey {
        ObservedPropertyKey {
            project_id: Uuid::from_u128(project),
            key: key.into(),
            events_7d: 1,
            max_daily_cardinality: card,
            first_seen_on: day(),
            last_seen_on: day(),
            redacted_values_7d: 0,
        }
    }

    #[test]
    fn high_cardinality_sets_excluded_idempotently() {
        const { assert!(EXCLUDED_CARDINALITY > HIGH_CARDINALITY) };
        let first = plan_property_keys(
            &[existing(1, "session_hash", "allowed", false)],
            &[obs_card(1, "session_hash", EXCLUDED_CARDINALITY + 1)],
            &HoldSet::default(),
        );
        assert_eq!(first[0].status, "excluded");
        assert!(first[0].high_cardinality);
        let second = plan_property_keys(
            &[existing(1, "session_hash", "excluded", true)],
            &[obs_card(1, "session_hash", EXCLUDED_CARDINALITY + 1)],
            &HoldSet::default(),
        );
        assert_eq!(second[0].status, "excluded");
        let under = plan_property_keys(
            &[existing(1, "session_hash", "excluded", true)],
            &[obs_card(1, "session_hash", EXCLUDED_CARDINALITY)],
            &HoldSet::default(),
        );
        assert_eq!(
            under[0].status, "excluded",
            "ADR/data-model do not say to clear excluded when cardinality drops"
        );
    }

    #[test]
    fn excluded_does_not_override_deleted_or_manual_denied() {
        assert!(
            plan_property_keys(
                &[existing(1, "gone", "deleted", false)],
                &[obs_card(1, "gone", EXCLUDED_CARDINALITY + 1)],
                &HoldSet::default(),
            )
            .is_empty()
        );
        let denied = plan_property_keys(
            &[existing(1, "blocked", "denied", false)],
            &[obs_card(1, "blocked", EXCLUDED_CARDINALITY + 1)],
            &HoldSet::default(),
        );
        assert_eq!(denied[0].status, "denied");
        let auto = plan_property_keys(
            &[existing(1, "overflow", "auto_denied", false)],
            &[obs_card(1, "overflow", EXCLUDED_CARDINALITY + 1)],
            &HoldSet::default(),
        );
        assert_eq!(auto[0].status, "excluded");
    }

    #[test]
    fn exactly_threshold_is_not_excluded() {
        let at = plan_property_keys(
            &[existing(1, "edge", "allowed", false)],
            &[obs_card(1, "edge", EXCLUDED_CARDINALITY)],
            &HoldSet::default(),
        );
        assert_eq!(at[0].status, "allowed");
        let fresh = plan_property_keys(
            &[],
            &[obs_card(1, "edge_new", EXCLUDED_CARDINALITY)],
            &HoldSet::default(),
        );
        assert_eq!(fresh[0].status, "allowed");
    }

    #[test]
    fn event_name_flags_over_500_and_id_like() {
        let observed = vec![
            ObservedEventName {
                project_id: Uuid::from_u128(1),
                name: "pageview".into(),
                events_7d: 10,
                source_class: "public_browser".into(),
                first_seen_on: day(),
                last_seen_on: day(),
                names_on_last_day: 501,
            },
            ObservedEventName {
                project_id: Uuid::from_u128(1),
                name: "550e8400-e29b-41d4-a716-446655440000".into(),
                events_7d: 1,
                source_class: "public_browser".into(),
                first_seen_on: day(),
                last_seen_on: day(),
                names_on_last_day: 501,
            },
        ];
        let planned = plan_event_names(&BTreeMap::new(), &observed);
        let by_name: BTreeMap<_, _> = planned.into_iter().map(|p| (p.name.clone(), p)).collect();
        let page = by_name.get("pageview").expect("pageview");
        assert!(page.over_daily_limit);
        assert!(page.newly_over_daily_limit);
        assert!(!page.probable_identifier);
        let id_like = by_name
            .get("550e8400-e29b-41d4-a716-446655440000")
            .expect("uuid name");
        assert!(id_like.probable_identifier);
        assert!(id_like.newly_probable_identifier);
    }
}

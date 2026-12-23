//! `listPropertyKeys`: the project's key registry as the registry job left it
//! (ADR-0005 пп. 10–11). Project-wide, like `event_name_registry`: one row per
//! key for both environments.
use super::{PgProjects, ProjectError, guard};
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_control::authz::Rule;
use metrilark_identity::SessionDigest;
use uuid::Uuid;

/// `PropertyKeyList.items` maxItems.
pub const LISTED_PROPERTY_KEYS: usize = 400;
/// Live keys (status ≠ `deleted`) a project may have before the registry job
/// auto-denies new ones (ADR-0005 п. 10; `LIVE_KEY_LIMIT` of the job).
pub const LIVE_PROPERTY_KEYS: usize = 100;

/// One registry row, without property values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyKeyRow {
    pub key: String,
    pub status: String,
    pub value_types: Vec<String>,
    pub events_7d: i64,
    pub max_daily_cardinality: i64,
    pub probable_identifier: bool,
    pub high_cardinality: bool,
    pub redacted_values_7d: i64,
    pub first_seen_on: NaiveDate,
    pub last_seen_on: NaiveDate,
}

/// What the registry screen gets: listed rows, the project-limit flag and
/// whether any key is held (the earliest hold, without its key name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyKeyListing {
    pub items: Vec<PropertyKeyRow>,
    pub over_project_limit: bool,
    pub held_at: Option<DateTime<Utc>>,
}

impl PgProjects {
    /// Registry rows of one project in one read-only snapshot. Keys under an
    /// open `property_key` hold are left out entirely (lifecycle.md: hidden
    /// until the operator decides); `deleted` keys stay, with their status.
    pub async fn list_property_keys(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
    ) -> Result<PropertyKeyListing, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let auth = guard::enter_read(&mut tx, digest, rule, org).await?;
        guard::project_read(&mut tx, org, project).await?;
        auth.step_up(rule)?;
        let holds = sqlx::query!(
            "/*cp:projects_property_keys_held*/ SELECT key_name,held_at FROM public.registry_hold WHERE kind='property_key' AND project_id=$1 AND confirmed_at IS NULL AND voided_at IS NULL",
            project
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        let held_at = holds.iter().map(|row| row.held_at).min();
        let held: Vec<String> = holds.into_iter().filter_map(|row| row.key_name).collect();
        // Held rows are dropped after the read, so read that many more.
        let wanted = i64::try_from(LISTED_PROPERTY_KEYS + held.len()).unwrap_or(i64::MAX);
        let rows = sqlx::query!(
            "/*cp:projects_property_keys_list*/ SELECT key,status,value_types,events_7d,max_daily_cardinality,probable_identifier,high_cardinality,redacted_values_7d,first_seen_on,last_seen_on FROM public.property_key_registry WHERE project_id=$1 ORDER BY events_7d DESC,key LIMIT $2",
            project,
            wanted
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        let probe = i64::try_from(LIVE_PROPERTY_KEYS + 1).unwrap_or(i64::MAX);
        let live = sqlx::query!(
            "/*cp:projects_property_keys_live*/ SELECT key FROM public.property_key_registry WHERE project_id=$1 AND status<>'deleted' LIMIT $2",
            project,
            probe
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        tx.commit().await.map_err(ProjectError::db)?;
        let rows = rows
            .into_iter()
            .map(|r| PropertyKeyRow {
                key: r.key,
                status: r.status,
                value_types: r.value_types,
                events_7d: r.events_7d,
                max_daily_cardinality: r.max_daily_cardinality,
                probable_identifier: r.probable_identifier,
                high_cardinality: r.high_cardinality,
                redacted_values_7d: r.redacted_values_7d,
                first_seen_on: r.first_seen_on,
                last_seen_on: r.last_seen_on,
            })
            .collect();
        Ok(PropertyKeyListing {
            items: listed(rows, &held),
            over_project_limit: live.len() > LIVE_PROPERTY_KEYS,
            held_at,
        })
    }
}

/// Drop held keys, order by `events_7d` descending then key bytewise (the
/// database collation may order `_` differently), keep the first 400.
fn listed(rows: Vec<PropertyKeyRow>, held: &[String]) -> Vec<PropertyKeyRow> {
    let mut rows: Vec<PropertyKeyRow> = rows
        .into_iter()
        .filter(|row| !held.contains(&row.key))
        .collect();
    rows.sort_by(|a, b| {
        b.events_7d
            .cmp(&a.events_7d)
            .then_with(|| a.key.as_bytes().cmp(b.key.as_bytes()))
    });
    rows.truncate(LISTED_PROPERTY_KEYS);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, events_7d: i64) -> PropertyKeyRow {
        let day = NaiveDate::from_ymd_opt(2026, 11, 10).expect("date");
        PropertyKeyRow {
            key: key.into(),
            status: "allowed".into(),
            value_types: vec![],
            events_7d,
            max_daily_cardinality: 1,
            probable_identifier: false,
            high_cardinality: false,
            redacted_values_7d: 0,
            first_seen_on: day,
            last_seen_on: day,
        }
    }

    fn keys(rows: &[PropertyKeyRow]) -> Vec<&str> {
        rows.iter().map(|r| r.key.as_str()).collect()
    }

    #[test]
    fn held_keys_are_left_out_and_order_is_events_then_key_bytes() {
        let rows = vec![
            row("plan_b", 5),
            row("held", 900),
            row("plan1", 5),
            row("plan", 5),
            row("busy", 40),
        ];
        let listed = listed(rows, &["held".into()]);
        // '1' (0x31) < '_' (0x5f): bytewise, whatever the collation says.
        assert_eq!(keys(&listed), ["busy", "plan", "plan1", "plan_b"]);
    }

    #[test]
    fn at_most_400_keys_are_listed() {
        let rows = (0..450)
            .map(|i| row(&format!("k{i:03}"), 1000 - i))
            .collect();
        let listed = listed(rows, &[]);
        assert_eq!(listed.len(), LISTED_PROPERTY_KEYS);
        assert_eq!(listed[0].key, "k000");
        assert_eq!(listed[399].key, "k399");
    }
}

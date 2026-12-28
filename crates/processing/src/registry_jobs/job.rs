//! ClickHouse → control-plane registry sync under `cp_collector`.

use super::plan::{
    ExistingPropertyKey, HoldSet, ObservedEventName, ObservedPropertyKey, plan_event_names,
    plan_property_keys, registry_window_start,
};
use super::unknown::{KnownObservations, report as report_unknown, retain_known};
use chrono::{DateTime, NaiveDate, Utc};
use clickhouse::Client;
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use thiserror::Error;
use tracing::{info, warn};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RegistryJobCounts {
    pub paused: bool,
    pub property_keys_upserted: u64,
    pub event_names_upserted: u64,
    /// Names unseen in the window whose `events_7d` was reset to 0.
    pub event_names_zeroed: u64,
    pub auto_denied: u64,
    pub probable_identifier_hooks: u64,
    pub over_daily_limit_hooks: u64,
    /// Projects of ClickHouse rows that have no control-plane row; their
    /// observations were dropped from this pass.
    pub unknown_projects: u64,
    /// Key and name observations dropped with them.
    pub unknown_project_rows: u64,
}

#[derive(Debug, Error)]
pub enum RegistryJobError {
    #[error("control-plane database error")]
    Db(#[from] sqlx::Error),
    #[error("clickhouse query failed")]
    ClickHouse(#[from] clickhouse::error::Error),
    #[error("control-plane clock unavailable")]
    ClockUnavailable,
}

/// Registry sync. Pool must be `cp_collector`; CH client must be `worker`.
#[derive(Debug, Clone)]
pub struct RegistryJobs {
    pool: PgPool,
    ch: Client,
}

impl RegistryJobs {
    pub fn new(pool: PgPool, ch: Client) -> Self {
        Self { pool, ch }
    }

    pub async fn server_now(&self) -> Result<DateTime<Utc>, RegistryJobError> {
        let row = sqlx::query!("/*cp:registry_clock*/ SELECT now() AS server_now")
            .fetch_one(&self.pool)
            .await?;
        row.server_now.ok_or(RegistryJobError::ClockUnavailable)
    }

    /// One pass (hourly/daily schedule). Same aggregation window (7d).
    pub async fn run(&self) -> Result<RegistryJobCounts, RegistryJobError> {
        let now = self.server_now().await?;
        self.run_at(now).await
    }

    pub async fn run_at(&self, now: DateTime<Utc>) -> Result<RegistryJobCounts, RegistryJobError> {
        if self.is_paused().await? {
            info!(
                target: "metrilark_processing::registry_jobs",
                "registry jobs paused; no-op"
            );
            return Ok(RegistryJobCounts {
                paused: true,
                ..RegistryJobCounts::default()
            });
        }

        let today = now.date_naive();
        let from = registry_window_start(today);
        let observed_keys = fetch_property_keys(&self.ch, from, today).await?;
        let observed_names = fetch_event_names(&self.ch, from, today).await?;

        self.apply_window(from, &observed_keys, &observed_names)
            .await
    }

    /// Apply a prepared observation set under project-row locks (live tests / CH-less).
    /// Names outside the set keep their counters.
    pub async fn apply_observed(
        &self,
        observed_keys: &[ObservedPropertyKey],
        observed_names: &[ObservedEventName],
    ) -> Result<RegistryJobCounts, RegistryJobError> {
        self.apply(None, observed_keys, observed_names).await
    }

    /// Apply the complete observation of the window starting at
    /// `window_start`, as a pass does: names last seen before it get
    /// `events_7d = 0` in the same transaction.
    pub async fn apply_window(
        &self,
        window_start: NaiveDate,
        observed_keys: &[ObservedPropertyKey],
        observed_names: &[ObservedEventName],
    ) -> Result<RegistryJobCounts, RegistryJobError> {
        self.apply(Some(window_start), observed_keys, observed_names)
            .await
    }

    async fn apply(
        &self,
        window_start: Option<NaiveDate>,
        observed_keys: &[ObservedPropertyKey],
        observed_names: &[ObservedEventName],
    ) -> Result<RegistryJobCounts, RegistryJobError> {
        let mut write = self.pool.begin().await?;
        if paused_in_tx(&mut write).await? {
            info!(
                target: "metrilark_processing::registry_jobs",
                "registry jobs paused; no-op"
            );
            return Ok(RegistryJobCounts {
                paused: true,
                ..RegistryJobCounts::default()
            });
        }

        // Serialize admission per project: FOR UPDATE on project before count+upsert
        // so two workers cannot both admit past the live-key limit.
        let mut project_ids: BTreeSet<Uuid> = BTreeSet::new();
        for row in observed_keys {
            project_ids.insert(row.project_id);
        }
        for row in observed_names {
            project_ids.insert(row.project_id);
        }
        // A project without a control-plane row (older backup restored over newer
        // ClickHouse data, or a failover that lost the newest projects) cannot be
        // referenced by the registry tables: its observations are dropped for this
        // pass instead of failing the transaction for every project (ADR-0007 п. 4).
        let mut known_projects: BTreeSet<Uuid> = BTreeSet::new();
        for project_id in &project_ids {
            let locked = sqlx::query!(
                "/*cp:registry_project_lock*/ SELECT id FROM public.project WHERE id=$1 FOR UPDATE",
                project_id
            )
            .fetch_optional(&mut *write)
            .await?;
            if locked.is_some() {
                known_projects.insert(*project_id);
            }
        }
        let KnownObservations {
            keys: observed_keys,
            names: observed_names,
            skipped,
        } = retain_known(observed_keys, observed_names, &known_projects);
        let observed_keys = observed_keys.as_slice();
        let observed_names = observed_names.as_slice();

        let existing = sqlx::query!(
            "/*cp:registry_keys_existing*/ SELECT project_id,key,status,probable_identifier FROM public.property_key_registry WHERE project_id IS NOT NULL"
        )
        .fetch_all(&mut *write)
        .await?;
        let existing_keys: Vec<ExistingPropertyKey> = existing
            .into_iter()
            .map(|row| ExistingPropertyKey {
                project_id: row.project_id,
                key: row.key,
                status: row.status,
                probable_identifier: row.probable_identifier,
            })
            .collect();

        // Hold is loaded so jobs never treat it as deletion (ADR hold after restore).
        let holds_rows = sqlx::query!(
            "/*cp:registry_holds*/ SELECT project_id,key_name FROM public.registry_hold WHERE kind='property_key' AND confirmed_at IS NULL AND voided_at IS NULL"
        )
        .fetch_all(&mut *write)
        .await?;
        let mut holds = HoldSet::default();
        for row in holds_rows {
            if let (Some(project), Some(key)) = (row.project_id, row.key_name) {
                holds.property_keys.insert((project, key));
            }
        }

        let name_flags = sqlx::query!(
            "/*cp:registry_names_flags*/ SELECT project_id,name,probable_identifier,over_daily_limit FROM public.event_name_registry WHERE project_id IS NOT NULL"
        )
        .fetch_all(&mut *write)
        .await?;
        let existing_name_flags: BTreeMap<(Uuid, String), (bool, bool)> = name_flags
            .into_iter()
            .map(|row| {
                (
                    (row.project_id, row.name),
                    (row.probable_identifier, row.over_daily_limit),
                )
            })
            .collect();

        let key_plans = plan_property_keys(&existing_keys, observed_keys, &holds);
        let name_plans = plan_event_names(&existing_name_flags, observed_names);

        let mut counts = RegistryJobCounts::default();
        for plan in &key_plans {
            // WHERE status <> deleted keeps the trigger happy and skips deleted.
            sqlx::query!(
                "/*cp:registry_key_upsert*/ INSERT INTO public.property_key_registry (project_id,key,status,value_types,events_7d,max_daily_cardinality,probable_identifier,high_cardinality,redacted_values_7d,first_seen_on,last_seen_on) VALUES ($1,$2,$3,'{}',$4,$5,$6,$7,$8,$9,$10) ON CONFLICT (project_id,key) DO UPDATE SET status=$3,events_7d=$4,max_daily_cardinality=$5,probable_identifier=$6,high_cardinality=$7,redacted_values_7d=$8,first_seen_on=CASE WHEN property_key_registry.first_seen_on<$9 THEN property_key_registry.first_seen_on ELSE $9 END,last_seen_on=CASE WHEN property_key_registry.last_seen_on>$10 THEN property_key_registry.last_seen_on ELSE $10 END WHERE property_key_registry.status IS DISTINCT FROM 'deleted'",
                plan.project_id,
                plan.key,
                plan.status,
                plan.events_7d,
                plan.max_daily_cardinality,
                plan.probable_identifier,
                plan.high_cardinality,
                plan.redacted_values_7d,
                plan.first_seen_on,
                plan.last_seen_on
            )
            .execute(&mut *write)
            .await?;
            counts.property_keys_upserted += 1;
            if plan.newly_auto_denied {
                counts.auto_denied += 1;
                info!(
                    target: "metrilark_processing::registry_jobs",
                    code = "registry_property_key_auto_denied",
                    project_id = %plan.project_id,
                    "registry property key auto-denied"
                );
                enqueue_registry_mail(
                    &mut write,
                    plan.project_id,
                    "registry.property_key_auto_denied",
                )
                .await?;
            }
            if plan.newly_probable_identifier {
                counts.probable_identifier_hooks += 1;
                info!(
                    target: "metrilark_processing::registry_jobs",
                    code = "registry_property_key_probable_identifier",
                    project_id = %plan.project_id,
                    "registry property key probable identifier"
                );
                enqueue_registry_mail(
                    &mut write,
                    plan.project_id,
                    "registry.property_key_probable_identifier",
                )
                .await?;
            }
        }

        let mut over_projects: HashSet<Uuid> = HashSet::new();
        for plan in &name_plans {
            sqlx::query!(
                "/*cp:registry_name_upsert*/ INSERT INTO public.event_name_registry (project_id,name,events_7d,source_class,first_seen_on,last_seen_on,probable_identifier,over_daily_limit) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT (project_id,name) DO UPDATE SET events_7d=$3,source_class=$4,first_seen_on=CASE WHEN event_name_registry.first_seen_on<$5 THEN event_name_registry.first_seen_on ELSE $5 END,last_seen_on=CASE WHEN event_name_registry.last_seen_on>$6 THEN event_name_registry.last_seen_on ELSE $6 END,probable_identifier=$7,over_daily_limit=$8",
                plan.project_id,
                plan.name,
                plan.events_7d,
                plan.source_class,
                plan.first_seen_on,
                plan.last_seen_on,
                plan.probable_identifier,
                plan.over_daily_limit
            )
            .execute(&mut *write)
            .await?;
            counts.event_names_upserted += 1;
            if plan.newly_probable_identifier {
                counts.probable_identifier_hooks += 1;
                info!(
                    target: "metrilark_processing::registry_jobs",
                    code = "registry_event_name_probable_identifier",
                    project_id = %plan.project_id,
                    "registry event name probable identifier"
                );
                enqueue_registry_mail(
                    &mut write,
                    plan.project_id,
                    "registry.event_name_probable_identifier",
                )
                .await?;
            }
            if plan.newly_over_daily_limit {
                over_projects.insert(plan.project_id);
            }
        }
        for project_id in over_projects {
            counts.over_daily_limit_hooks += 1;
            info!(
                target: "metrilark_processing::registry_jobs",
                code = "registry_event_names_over_daily_limit",
                project_id = %project_id,
                "registry event names over daily limit"
            );
            enqueue_registry_mail(
                &mut write,
                project_id,
                "registry.event_names_over_daily_limit",
            )
            .await?;
        }

        if let Some(window_start) = window_start {
            counts.event_names_zeroed = zero_unseen_event_names(&mut write, window_start).await?;
        }

        write.commit().await?;
        // Counted after the commit: a pass that rolls back is retried and would
        // count the same rows twice.
        report_unknown(&skipped);
        counts.unknown_projects = skipped.projects;
        counts.unknown_project_rows = skipped.rows();
        info!(
            target: "metrilark_processing::registry_jobs",
            property_keys = counts.property_keys_upserted,
            event_names = counts.event_names_upserted,
            event_names_zeroed = counts.event_names_zeroed,
            "registry jobs pass complete"
        );
        Ok(counts)
    }

    async fn is_paused(&self) -> Result<bool, RegistryJobError> {
        let mut tx = self.pool.begin().await?;
        let paused = paused_in_tx(&mut tx).await?;
        tx.commit().await?;
        Ok(paused)
    }
}

async fn paused_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<bool, RegistryJobError> {
    let pause = sqlx::query!(
        "/*cp:registry_pause*/ SELECT job FROM public.maintenance_pause WHERE job IN ('all')"
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(pause.iter().any(|row| row.job == "all"))
}

/// The upsert only touches names observed in the window, so a name that
/// stopped arriving would keep its last non-zero `events_7d` forever and
/// stay high in listEventNames. Its `last_seen_on` is before the window.
async fn zero_unseen_event_names(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    window_start: NaiveDate,
) -> Result<u64, RegistryJobError> {
    let done = sqlx::query!(
        "/*cp:registry_name_stale_zero*/ UPDATE public.event_name_registry SET events_7d=0 WHERE last_seen_on<$1 AND events_7d<>0",
        window_start
    )
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected())
}

/// One outbox wave per flag transition; body has no key/event names (3-04 S5).
async fn enqueue_registry_mail(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project_id: Uuid,
    kind: &str,
) -> Result<(), RegistryJobError> {
    sqlx::query!(
        "/*cp:registry_flag_mail*/ SELECT public.registry_flag_mail($1, $2)",
        project_id,
        kind
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

// RowBinary carries UUID and Date in ClickHouse's own layout: without these
// adapters every non-empty answer failed to decode, so the pass never learned
// a key or a name from real events (found by the 4-13 B1 stand lever).
#[derive(Debug, clickhouse::Row, serde::Deserialize)]
struct KeyRow {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    key: String,
    events_7d: u64,
    max_daily_cardinality: u64,
    #[serde(with = "clickhouse::serde::chrono::date")]
    first_seen_on: NaiveDate,
    #[serde(with = "clickhouse::serde::chrono::date")]
    last_seen_on: NaiveDate,
}

#[derive(Debug, clickhouse::Row, serde::Deserialize)]
struct NameRow {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    name: String,
    events_7d: u64,
    source_class: String,
    #[serde(with = "clickhouse::serde::chrono::date")]
    first_seen_on: NaiveDate,
    #[serde(with = "clickhouse::serde::chrono::date")]
    last_seen_on: NaiveDate,
    names_on_last_day: u64,
}

async fn fetch_property_keys(
    ch: &Client,
    from: NaiveDate,
    to: NaiveDate,
) -> Result<Vec<ObservedPropertyKey>, RegistryJobError> {
    const FETCH_PROPERTY_KEYS_SQL: &str = r#"
SELECT
  project_id,
  key,
  toUInt64(sum(events)) AS events_7d,
  toUInt64(max(daily_card)) AS max_daily_cardinality,
  min(d) AS first_seen_on,
  max(d) AS last_seen_on
FROM (
  SELECT
    project_id,
    analytic_date AS d,
    arrayJoin(mapKeys(properties)) AS key,
    count() AS events,
    uniqExact(properties[key]) AS daily_card
  FROM events_raw
  WHERE analytic_date >= {from:Date} AND analytic_date <= {to:Date}
  GROUP BY project_id, d, key
  UNION ALL
  SELECT
    project_id,
    analytic_date AS d,
    arrayJoin(mapKeys(properties)) AS key,
    count() AS events,
    uniqExact(properties[key]) AS daily_card
  FROM events_raw_staging
  WHERE analytic_date >= {from:Date} AND analytic_date <= {to:Date}
  GROUP BY project_id, d, key
)
GROUP BY project_id, key
ORDER BY project_id, key
"#;
    let rows = ch
        .query(FETCH_PROPERTY_KEYS_SQL)
        .param("from", from)
        .param("to", to)
        .fetch_all::<KeyRow>()
        .await;
    match rows {
        Ok(rows) => Ok(rows
            .into_iter()
            .map(|row| ObservedPropertyKey {
                project_id: row.project_id,
                key: row.key,
                events_7d: i64::try_from(row.events_7d).unwrap_or(i64::MAX),
                max_daily_cardinality: i64::try_from(row.max_daily_cardinality).unwrap_or(i64::MAX),
                first_seen_on: row.first_seen_on,
                last_seen_on: row.last_seen_on,
                redacted_values_7d: 0,
            })
            .collect()),
        Err(error) => {
            warn!(
                target: "metrilark_processing::registry_jobs",
                code = "registry_clickhouse_keys_failed",
                "registry property key query failed"
            );
            Err(RegistryJobError::ClickHouse(error))
        }
    }
}

/// Names of real events only: an engagement signal's name is the tracker's
/// own and must not take a slot of the project's registry (ADR-0011).
async fn fetch_event_names(
    ch: &Client,
    from: NaiveDate,
    to: NaiveDate,
) -> Result<Vec<ObservedEventName>, RegistryJobError> {
    const FETCH_EVENT_NAMES_SQL: &str = r#"
WITH daily AS (
  SELECT project_id, analytic_date AS d, name,
         count() AS events,
         toString(source_class) AS source_class
  FROM (
    SELECT project_id, analytic_date, name, source_class FROM events_raw
    WHERE analytic_date >= {from:Date} AND analytic_date <= {to:Date}
      AND pageview_id = ''
    UNION ALL
    SELECT project_id, analytic_date, name, source_class FROM events_raw_staging
    WHERE analytic_date >= {from:Date} AND analytic_date <= {to:Date}
      AND pageview_id = ''
  )
  GROUP BY project_id, d, name, source_class
),
day_counts AS (
  SELECT project_id, d, countDistinct(name) AS names_on_day FROM daily GROUP BY project_id, d
)
SELECT
  daily.project_id AS project_id,
  daily.name AS name,
  toUInt64(sum(daily.events)) AS events_7d,
  anyHeavy(daily.source_class) AS source_class,
  min(daily.d) AS first_seen_on,
  max(daily.d) AS last_seen_on,
  toUInt64(max(day_counts.names_on_day)) AS names_on_last_day
FROM daily
INNER JOIN day_counts USING (project_id, d)
GROUP BY project_id, name
ORDER BY project_id, name
"#;
    let rows = ch
        .query(FETCH_EVENT_NAMES_SQL)
        .param("from", from)
        .param("to", to)
        .fetch_all::<NameRow>()
        .await;
    match rows {
        Ok(rows) => Ok(rows
            .into_iter()
            .map(|row| ObservedEventName {
                project_id: row.project_id,
                name: row.name,
                events_7d: i64::try_from(row.events_7d).unwrap_or(i64::MAX),
                source_class: if row.source_class == "trusted_server" {
                    "trusted_server".into()
                } else {
                    "public_browser".into()
                },
                first_seen_on: row.first_seen_on,
                last_seen_on: row.last_seen_on,
                names_on_last_day: usize::try_from(row.names_on_last_day).unwrap_or(usize::MAX),
            })
            .collect()),
        Err(error) => {
            warn!(
                target: "metrilark_processing::registry_jobs",
                code = "registry_clickhouse_names_failed",
                "registry event name query failed"
            );
            Err(RegistryJobError::ClickHouse(error))
        }
    }
}

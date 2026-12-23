//! ClickHouse REPLACE PARTITION day build (ADR-0006 §6).
//!
//! Tables replaced in order: `agg_dim_daily` → `agg_15m` → `visits` →
//! `diag_daily` → `agg_day` last. Scratch tables live in `build_tmp`.
//!
//! Rebuild projects get a full F from `events_raw FINAL` (see `compute`).
//! The `agg_day` marker is written only when that F completed for the project
//! (fail-closed: no zero stubs).

use super::compute::{build_day, strip_deleted_keys};
use super::plan::{CURRENT_METRICS_V, ProjectDay, SourceCursor};
use crate::mapping::RawEvent;
use crate::registry::RegistrySnapshot;
use chrono::{DateTime, NaiveDate, Utc};
use clickhouse::Client;
use thiserror::Error;
use uuid::Uuid;

/// Destination tables, REPLACE order (agg_day last).
pub const REPLACE_ORDER: &[&str] = &[
    "agg_dim_daily",
    "agg_15m",
    "visits",
    "diag_daily",
    "agg_day",
];

/// Closed set of rebuild destinations — one static SQL template per table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RebuildTable {
    AggDimDaily,
    Agg15m,
    Visits,
    DiagDaily,
    AggDay,
}

impl RebuildTable {
    const ALL: [Self; 5] = [
        Self::AggDimDaily,
        Self::Agg15m,
        Self::Visits,
        Self::DiagDaily,
        Self::AggDay,
    ];

    fn scratch(self) -> &'static str {
        match self {
            Self::AggDimDaily => "build_agg_dim_daily",
            Self::Agg15m => "build_agg_15m",
            Self::Visits => "build_visits",
            Self::DiagDaily => "build_diag_daily",
            Self::AggDay => "build_agg_day",
        }
    }
}

const DROP_AGG_DIM_DAILY: &str = "DROP TABLE IF EXISTS build_tmp.build_agg_dim_daily SYNC";
const DROP_AGG_15M: &str = "DROP TABLE IF EXISTS build_tmp.build_agg_15m SYNC";
const DROP_VISITS: &str = "DROP TABLE IF EXISTS build_tmp.build_visits SYNC";
const DROP_DIAG_DAILY: &str = "DROP TABLE IF EXISTS build_tmp.build_diag_daily SYNC";
const DROP_AGG_DAY: &str = "DROP TABLE IF EXISTS build_tmp.build_agg_day SYNC";

const CREATE_AGG_DIM_DAILY: &str =
    "CREATE TABLE build_tmp.build_agg_dim_daily AS metrilark.agg_dim_daily";
const CREATE_AGG_15M: &str = "CREATE TABLE build_tmp.build_agg_15m AS metrilark.agg_15m";
const CREATE_VISITS: &str = "CREATE TABLE build_tmp.build_visits AS metrilark.visits";
const CREATE_DIAG_DAILY: &str = "CREATE TABLE build_tmp.build_diag_daily AS metrilark.diag_daily";
const CREATE_AGG_DAY: &str = "CREATE TABLE build_tmp.build_agg_day AS metrilark.agg_day";

const REPLACE_AGG_DIM_DAILY: &str = "ALTER TABLE metrilark.agg_dim_daily REPLACE PARTITION {day:Date} \
     FROM build_tmp.build_agg_dim_daily \
     SETTINGS allow_replace_partition_from_empty_source = 1";
const REPLACE_AGG_15M: &str = "ALTER TABLE metrilark.agg_15m REPLACE PARTITION {day:Date} \
     FROM build_tmp.build_agg_15m \
     SETTINGS allow_replace_partition_from_empty_source = 1";
const REPLACE_VISITS: &str = "ALTER TABLE metrilark.visits REPLACE PARTITION {day:Date} \
     FROM build_tmp.build_visits \
     SETTINGS allow_replace_partition_from_empty_source = 1";
const REPLACE_DIAG_DAILY: &str = "ALTER TABLE metrilark.diag_daily REPLACE PARTITION {day:Date} \
     FROM build_tmp.build_diag_daily \
     SETTINGS allow_replace_partition_from_empty_source = 1";
const REPLACE_AGG_DAY: &str = "ALTER TABLE metrilark.agg_day REPLACE PARTITION {day:Date} \
     FROM build_tmp.build_agg_day \
     SETTINGS allow_replace_partition_from_empty_source = 1";

const COPY_AGG_DIM_DAILY: &str = "INSERT INTO build_tmp.build_agg_dim_daily \
     SELECT * FROM metrilark.agg_dim_daily \
     WHERE analytic_date = toDate({day:String}) \
       AND (empty({orgs:Array(UUID)}) OR organization_id NOT IN {orgs:Array(UUID)}) \
       AND NOT arrayExists( \
             (p, g) -> (project_id = p AND generation <= g), \
             {fence_projects:Array(UUID)}, {fence_gens:Array(UInt64)}) \
       AND NOT arrayExists( \
             (p, d) -> (project_id = p AND dimension = d), \
             {dk_projects:Array(UUID)}, {dk_dims:Array(String)}) \
       AND NOT arrayExists( \
             (p, e) -> (project_id = p AND environment_id = e), \
             {rebuild_projects:Array(UUID)}, {rebuild_envs:Array(UUID)})";
const COPY_AGG_15M: &str = "INSERT INTO build_tmp.build_agg_15m \
     SELECT * FROM metrilark.agg_15m \
     WHERE analytic_date = toDate({day:String}) \
       AND (empty({orgs:Array(UUID)}) OR organization_id NOT IN {orgs:Array(UUID)}) \
       AND NOT arrayExists( \
             (p, g) -> (project_id = p AND generation <= g), \
             {fence_projects:Array(UUID)}, {fence_gens:Array(UInt64)}) \
       AND NOT arrayExists( \
             (p, e) -> (project_id = p AND environment_id = e), \
             {rebuild_projects:Array(UUID)}, {rebuild_envs:Array(UUID)})";
const COPY_VISITS: &str = "INSERT INTO build_tmp.build_visits \
     SELECT * FROM metrilark.visits \
     WHERE analytic_date = toDate({day:String}) \
       AND (empty({orgs:Array(UUID)}) OR organization_id NOT IN {orgs:Array(UUID)}) \
       AND NOT arrayExists( \
             (p, g) -> (project_id = p AND generation <= g), \
             {fence_projects:Array(UUID)}, {fence_gens:Array(UInt64)}) \
       AND NOT arrayExists( \
             (p, e) -> (project_id = p AND environment_id = e), \
             {rebuild_projects:Array(UUID)}, {rebuild_envs:Array(UUID)})";
const COPY_DIAG_DAILY: &str = "INSERT INTO build_tmp.build_diag_daily \
     SELECT * FROM metrilark.diag_daily \
     WHERE analytic_date = toDate({day:String}) \
       AND (empty({orgs:Array(UUID)}) OR organization_id NOT IN {orgs:Array(UUID)}) \
       AND NOT arrayExists( \
             (p, g) -> (project_id = p AND generation <= g), \
             {fence_projects:Array(UUID)}, {fence_gens:Array(UInt64)}) \
       AND NOT ( \
             has({diag_kinds:Array(String)}, kind) \
             AND arrayExists( \
                   (p, k) -> (project_id = p AND key = k), \
                   {dk_projects:Array(UUID)}, {dk_keys:Array(String)}) \
           ) \
       AND NOT arrayExists( \
             (p, e) -> (project_id = p AND environment_id = e), \
             {rebuild_projects:Array(UUID)}, {rebuild_envs:Array(UUID)})";
const COPY_AGG_DAY: &str = "INSERT INTO build_tmp.build_agg_day \
     SELECT * FROM metrilark.agg_day \
     WHERE analytic_date = toDate({day:String}) \
       AND (empty({orgs:Array(UUID)}) OR organization_id NOT IN {orgs:Array(UUID)}) \
       AND NOT arrayExists( \
             (p, g) -> (project_id = p AND generation <= g), \
             {fence_projects:Array(UUID)}, {fence_gens:Array(UInt64)}) \
       AND NOT arrayExists( \
             (p, e) -> (project_id = p AND environment_id = e), \
             {rebuild_projects:Array(UUID)}, {rebuild_envs:Array(UUID)})";

#[derive(Debug, Error)]
pub enum BuildChError {
    #[error("clickhouse: {0}")]
    ClickHouse(#[from] clickhouse::error::Error),
    #[error("builder invariant: {0}")]
    Invariant(&'static str),
    /// An armed [`super::crash`] stop (`test-hooks` only).
    #[cfg(feature = "test-hooks")]
    #[error("injected builder crash: {0:?}")]
    Injected(super::crash::ReplaceCrash),
}

/// Inputs for one partition rebuild.
#[derive(Debug, Clone)]
pub struct BuildDayRequest {
    pub day: NaiveDate,
    /// Projects that must be recalculated from raw; others are copied.
    pub rebuild: Vec<(Uuid, Uuid)>,
    /// Checkpoint cursor stamped into new `agg_day` rows.
    pub source: SourceCursor,
    /// Deletion registry applied to both copy and recalculation (п. 6 шаг 3).
    pub registry: RegistrySnapshot,
    /// ADR-0006 §6 step 1: REPLACE `agg_day` without rebuild projects before the
    /// full five-table rebuild (explicit command, or rebuild of a day that already
    /// has a marker — so a mid-REPLACE crash leaves the day unmarked).
    pub invalidate_marker_first: bool,
}

/// Parallel arrays for copy-filter server params (deletion registry + rebuild set).
struct CopyFilterParams {
    orgs: Vec<Uuid>,
    fence_projects: Vec<Uuid>,
    fence_gens: Vec<u64>,
    rebuild_projects: Vec<Uuid>,
    rebuild_envs: Vec<Uuid>,
    dk_projects: Vec<Uuid>,
    dk_dims: Vec<String>,
    dk_keys: Vec<String>,
    diag_kinds: Vec<String>,
}

impl CopyFilterParams {
    fn new(registry: &RegistrySnapshot, rebuild: &[(Uuid, Uuid)]) -> Self {
        let orgs: Vec<Uuid> = registry.organizations.iter().copied().collect();
        let mut fence_projects = Vec::with_capacity(registry.projects.len());
        let mut fence_gens = Vec::with_capacity(registry.projects.len());
        for (project, up_to) in &registry.projects {
            fence_projects.push(*project);
            fence_gens.push(*up_to);
        }
        let mut rebuild_projects = Vec::with_capacity(rebuild.len());
        let mut rebuild_envs = Vec::with_capacity(rebuild.len());
        for (project, environment) in rebuild {
            rebuild_projects.push(*project);
            rebuild_envs.push(*environment);
        }
        let mut dk_projects = Vec::new();
        let mut dk_dims = Vec::new();
        let mut dk_keys = Vec::new();
        for (project, keys) in &registry.deleted_keys {
            for key in keys {
                dk_projects.push(*project);
                dk_dims.push(format!("prop:{key}"));
                dk_keys.push(key.clone());
            }
        }
        // Keep parallel arrays aligned for dim vs key filters (same project list).
        // Dim filter uses dk_dims; key filter uses dk_keys — both zip with dk_projects.
        Self {
            orgs,
            fence_projects,
            fence_gens,
            rebuild_projects,
            rebuild_envs,
            dk_projects,
            dk_dims,
            dk_keys,
            diag_kinds: ["redacted_key", "removed_key", "redaction_rule"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        }
    }
}

/// Drop leftover scratch tables from a previous crash (ADR-0006 §6).
///
/// Scratch names are fixed per destination table (one build at a time under the
/// maintenance lock). `day` remains in the signature for callers; `None` skips.
pub async fn cleanup_scratch(client: &Client, day: Option<NaiveDate>) -> Result<(), BuildChError> {
    if day.is_none() {
        return Ok(());
    }
    for table in RebuildTable::ALL {
        drop_scratch(client, table).await?;
    }
    Ok(())
}

async fn drop_scratch(client: &Client, table: RebuildTable) -> Result<(), BuildChError> {
    match table {
        RebuildTable::AggDimDaily => client.query(DROP_AGG_DIM_DAILY).execute().await?,
        RebuildTable::Agg15m => client.query(DROP_AGG_15M).execute().await?,
        RebuildTable::Visits => client.query(DROP_VISITS).execute().await?,
        RebuildTable::DiagDaily => client.query(DROP_DIAG_DAILY).execute().await?,
        RebuildTable::AggDay => client.query(DROP_AGG_DAY).execute().await?,
    }
    Ok(())
}

async fn create_scratch(client: &Client, table: RebuildTable) -> Result<(), BuildChError> {
    match table {
        RebuildTable::AggDimDaily => client.query(CREATE_AGG_DIM_DAILY).execute().await?,
        RebuildTable::Agg15m => client.query(CREATE_AGG_15M).execute().await?,
        RebuildTable::Visits => client.query(CREATE_VISITS).execute().await?,
        RebuildTable::DiagDaily => client.query(CREATE_DIAG_DAILY).execute().await?,
        RebuildTable::AggDay => client.query(CREATE_AGG_DAY).execute().await?,
    }
    Ok(())
}

async fn replace_scratch(
    client: &Client,
    table: RebuildTable,
    day: &str,
) -> Result<(), BuildChError> {
    match table {
        RebuildTable::AggDimDaily => {
            client
                .query(REPLACE_AGG_DIM_DAILY)
                .param("day", day)
                .execute()
                .await?
        }
        RebuildTable::Agg15m => {
            client
                .query(REPLACE_AGG_15M)
                .param("day", day)
                .execute()
                .await?
        }
        RebuildTable::Visits => {
            client
                .query(REPLACE_VISITS)
                .param("day", day)
                .execute()
                .await?
        }
        RebuildTable::DiagDaily => {
            client
                .query(REPLACE_DIAG_DAILY)
                .param("day", day)
                .execute()
                .await?
        }
        RebuildTable::AggDay => {
            client
                .query(REPLACE_AGG_DAY)
                .param("day", day)
                .execute()
                .await?
        }
    }
    Ok(())
}

async fn run_copy(
    client: &Client,
    table: RebuildTable,
    day: &str,
    filter: &CopyFilterParams,
) -> Result<(), BuildChError> {
    match table {
        RebuildTable::AggDimDaily => {
            client
                .query(COPY_AGG_DIM_DAILY)
                .param("day", day)
                .param("orgs", &filter.orgs)
                .param("fence_projects", &filter.fence_projects)
                .param("fence_gens", &filter.fence_gens)
                .param("rebuild_projects", &filter.rebuild_projects)
                .param("rebuild_envs", &filter.rebuild_envs)
                .param("dk_projects", &filter.dk_projects)
                .param("dk_dims", &filter.dk_dims)
                .execute()
                .await?;
        }
        RebuildTable::Agg15m => {
            client
                .query(COPY_AGG_15M)
                .param("day", day)
                .param("orgs", &filter.orgs)
                .param("fence_projects", &filter.fence_projects)
                .param("fence_gens", &filter.fence_gens)
                .param("rebuild_projects", &filter.rebuild_projects)
                .param("rebuild_envs", &filter.rebuild_envs)
                .execute()
                .await?;
        }
        RebuildTable::Visits => {
            client
                .query(COPY_VISITS)
                .param("day", day)
                .param("orgs", &filter.orgs)
                .param("fence_projects", &filter.fence_projects)
                .param("fence_gens", &filter.fence_gens)
                .param("rebuild_projects", &filter.rebuild_projects)
                .param("rebuild_envs", &filter.rebuild_envs)
                .execute()
                .await?;
        }
        RebuildTable::DiagDaily => {
            client
                .query(COPY_DIAG_DAILY)
                .param("day", day)
                .param("orgs", &filter.orgs)
                .param("fence_projects", &filter.fence_projects)
                .param("fence_gens", &filter.fence_gens)
                .param("rebuild_projects", &filter.rebuild_projects)
                .param("rebuild_envs", &filter.rebuild_envs)
                .param("dk_projects", &filter.dk_projects)
                .param("dk_keys", &filter.dk_keys)
                .param("diag_kinds", &filter.diag_kinds)
                .execute()
                .await?;
        }
        RebuildTable::AggDay => {
            client
                .query(COPY_AGG_DAY)
                .param("day", day)
                .param("orgs", &filter.orgs)
                .param("fence_projects", &filter.fence_projects)
                .param("fence_gens", &filter.fence_gens)
                .param("rebuild_projects", &filter.rebuild_projects)
                .param("rebuild_envs", &filter.rebuild_envs)
                .execute()
                .await?;
        }
    }
    Ok(())
}

/// ADR-0006 §6 step 1: replace `agg_day` partition with a copy that omits the
/// rebuild projects (marker removed → day read from raw until full rebuild).
pub async fn invalidate_agg_day_markers(
    client: &Client,
    day: NaiveDate,
    rebuild: &[(Uuid, Uuid)],
    registry: &RegistrySnapshot,
) -> Result<(), BuildChError> {
    if rebuild.is_empty() {
        return Ok(());
    }
    cleanup_scratch(client, Some(day)).await?;
    let day_s = day.to_string();
    let filter = CopyFilterParams::new(registry, rebuild);
    let table = RebuildTable::AggDay;
    create_scratch(client, table).await?;
    run_copy(client, table, day_s.as_str(), &filter).await?;
    replace_scratch(client, table, day_s.as_str()).await?;
    cleanup_scratch(client, Some(day)).await?;
    Ok(())
}

/// Build one analytic day partition under the builder ClickHouse user.
pub async fn replace_day(client: &Client, req: &BuildDayRequest) -> Result<(), BuildChError> {
    if req.invalidate_marker_first {
        invalidate_agg_day_markers(client, req.day, &req.rebuild, &req.registry).await?;
    }
    cleanup_scratch(client, Some(req.day)).await?;
    let day = req.day.to_string();
    let filter = CopyFilterParams::new(&req.registry, &req.rebuild);

    for table in RebuildTable::ALL {
        create_scratch(client, table).await?;
    }

    // Copy non-rebuild project rows with deletion registry applied (п. 6 шаг 3).
    for table in RebuildTable::ALL {
        run_copy(client, table, day.as_str(), &filter).await?;
    }

    let built_at = Utc::now();
    for (project_id, environment_id) in &req.rebuild {
        let raw = fetch_raw_day(client, req.day, *project_id, *environment_id).await?;
        let filtered = apply_registry(raw, &req.registry);
        let day_build = build_day(&filtered, req.source, built_at);

        // Fail-closed: write derived tables first; agg_day marker only when F is complete.
        insert_scratch(
            client,
            RebuildTable::AggDimDaily.scratch(),
            &day_build.agg_dim,
        )
        .await?;
        insert_scratch(client, RebuildTable::Agg15m.scratch(), &day_build.agg_15m).await?;
        insert_scratch(client, RebuildTable::Visits.scratch(), &day_build.visits).await?;
        insert_scratch(client, RebuildTable::DiagDaily.scratch(), &day_build.diag).await?;
        if let Some(agg) = day_build.agg_day {
            insert_scratch(client, RebuildTable::AggDay.scratch(), &[agg]).await?;
        }
        // No rows → no marker (ADR-0006 §6); rows without metric population get
        // a zero marker (compute::build_day).
    }

    #[cfg(feature = "test-hooks")]
    injected(super::crash::ReplaceCrash::BeforeReplace)?;
    for table in RebuildTable::ALL {
        replace_scratch(client, table, day.as_str()).await?;
        #[cfg(feature = "test-hooks")]
        if table == RebuildTable::ALL[0] {
            injected(super::crash::ReplaceCrash::MidReplace)?;
        }
    }
    #[cfg(feature = "test-hooks")]
    injected(super::crash::ReplaceCrash::AfterReplace)?;

    cleanup_scratch(client, Some(req.day)).await?;
    Ok(())
}

/// Stops the build as a crash would when `point` is armed (3-07 S4).
#[cfg(feature = "test-hooks")]
fn injected(point: super::crash::ReplaceCrash) -> Result<(), BuildChError> {
    if super::crash::fires(point) {
        Err(BuildChError::Injected(point))
    } else {
        Ok(())
    }
}

fn apply_registry(rows: Vec<RawEvent>, registry: &RegistrySnapshot) -> Vec<RawEvent> {
    rows.into_iter()
        .filter(|r| !registry.drops_event(r.organization_id, r.project_id, r.generation))
        .map(|r| {
            let keys = registry.keys_for(r.project_id);
            strip_deleted_keys(r, &keys)
        })
        .collect()
}

async fn fetch_raw_day(
    client: &Client,
    day: NaiveDate,
    project_id: Uuid,
    environment_id: Uuid,
) -> Result<Vec<RawEvent>, BuildChError> {
    // FINAL + do_not_merge_across_partitions (ADR-0006 §7). `events_raw` only
    // (ADR-0006 §6 step 3): staging environments are not built, and
    // diagnostics never enter production aggregates (review 3-07 M1).
    let rows = client
        .query(BUILDER_RAW_DAY)
        .param("day", day.to_string())
        .param("project", project_id)
        .param("environment", environment_id)
        .fetch_all::<RawEvent>()
        .await?;
    Ok(rows)
}

const BUILDER_RAW_DAY: &str = include_str!("builder_raw_day.ch.sql");

/// RowBinary insert of one scratch table; scratch tables live in `build_tmp`,
/// and the insert is relative to the client database.
async fn insert_scratch<T>(
    client: &Client,
    scratch_table: &str,
    rows: &[T],
) -> Result<(), BuildChError>
where
    T: clickhouse::RowOwned + clickhouse::RowWrite,
{
    if rows.is_empty() {
        return Ok(());
    }
    let tmp = client.clone().with_database("build_tmp");
    let mut insert = tmp.insert::<T>(scratch_table).await?;
    for row in rows {
        insert.write(row).await?;
    }
    insert.end().await?;
    Ok(())
}

/// Read `agg_day` marker for a project-day, if any.
pub async fn fetch_marker(
    client: &Client,
    day: ProjectDay,
) -> Result<Option<super::plan::AggDayMarker>, BuildChError> {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        metrics_v: u16,
        source_epoch: u32,
        source_txid: u64,
        source_seq: i64,
    }
    let row = client
        .query(
            "SELECT metrics_v, source_epoch, source_txid, source_seq \
             FROM metrilark.agg_day \
             WHERE project_id = {project:UUID} \
               AND environment_id = {environment:UUID} \
               AND analytic_date = toDate({day:String}) \
             LIMIT 1",
        )
        .param("project", day.project_id)
        .param("environment", day.environment_id)
        .param("day", day.analytic_date.to_string())
        .fetch_optional::<Row>()
        .await?;
    Ok(row.map(|r| super::plan::AggDayMarker {
        metrics_v: r.metrics_v,
        source: SourceCursor {
            epoch: r.source_epoch,
            txid: r.source_txid,
            seq: r.source_seq,
        },
    }))
}

/// Max dirty_days cursor for a project-day.
pub async fn fetch_max_dirty(
    client: &Client,
    day: ProjectDay,
) -> Result<Option<SourceCursor>, BuildChError> {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        journal_epoch: u32,
        journal_txid: u64,
        journal_seq: i64,
    }
    let row = client
        .query(
            "SELECT journal_epoch, journal_txid, journal_seq \
             FROM metrilark.dirty_days \
             WHERE project_id = {project:UUID} \
               AND environment_id = {environment:UUID} \
               AND analytic_date = toDate({day:String}) \
             ORDER BY journal_epoch DESC, journal_txid DESC, journal_seq DESC \
             LIMIT 1",
        )
        .param("project", day.project_id)
        .param("environment", day.environment_id)
        .param("day", day.analytic_date.to_string())
        .fetch_optional::<Row>()
        .await?;
    Ok(row.map(|r| SourceCursor {
        epoch: r.journal_epoch,
        txid: r.journal_txid,
        seq: r.journal_seq,
    }))
}

/// Probe: builder must not hold ALTER DELETE on raw (Дополнение 3-01).
pub async fn builder_lacks_raw_alter_delete(client: &Client) -> Result<bool, BuildChError> {
    let result = client
        .query("ALTER TABLE metrilark.events_raw DELETE WHERE 1 = 0")
        .execute()
        .await;
    Ok(result.is_err())
}

/// Recompute `agg_day` counters from raw for night verify (visit fields included).
pub async fn recompute_agg_day_snapshot(
    client: &Client,
    day: ProjectDay,
    registry: &RegistrySnapshot,
) -> Result<Option<super::verify::AggDaySnapshot>, BuildChError> {
    let raw = fetch_raw_day(
        client,
        day.analytic_date,
        day.project_id,
        day.environment_id,
    )
    .await?;
    let filtered = apply_registry(raw, registry);
    let built = build_day(
        &filtered,
        SourceCursor {
            epoch: 0,
            txid: 0,
            seq: 0,
        },
        DateTime::<Utc>::UNIX_EPOCH,
    );
    Ok(built.agg_day.map(|a| super::verify::AggDaySnapshot {
        project_id: a.project_id,
        environment_id: a.environment_id,
        analytic_date: a.analytic_date,
        metrics_v: a.metrics_v,
        visitors: a.visitors,
        visits: a.visits,
        pageviews: a.pageviews,
        events: a.events,
        server_events: a.server_events,
    }))
}

#[allow(dead_code)] // used by tests / verify path wiring
pub(crate) fn current_metrics_v() -> u16 {
    CURRENT_METRICS_V
}

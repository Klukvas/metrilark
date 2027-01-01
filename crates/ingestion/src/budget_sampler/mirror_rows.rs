//! Signed mirror projection and organization-preserving bounded batches.
use super::QuotaWindow;
use chrono::{DateTime, Utc};
use metrilark_metering::{QuotaLimits, quota_stopped};
use sqlx::Error;
use sqlx::PgConnection;
use sqlx::Row as _;
use uuid::Uuid;

// Must never exceed the cardinality check of public.quota_state_upsert
// (migration 202701010001: 1250 states / 2500 projects). Whatever does not fit
// goes in the next call of the same cycle, or the next cycle if the bound expires.
pub(crate) const MAX_STATES: usize = 1_250;
pub(crate) const MAX_PROJECTS: usize = 2_500;

#[derive(Clone, Debug, PartialEq, Eq, Hash, sqlx::Type)]
#[sqlx(type_name = "public.quota_state_input")]
pub(crate) struct State {
    pub organization_id: Uuid,
    pub window_start: DateTime<Utc>,
    pub stop_state: Vec<String>,
    pub seeded_epoch: i32,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash, sqlx::Type)]
#[sqlx(type_name = "public.quota_state_project_input")]
pub(crate) struct Project {
    pub organization_id: Uuid,
    pub window_start: DateTime<Utc>,
    pub project_id: Uuid,
    pub prod_accepted: i64,
    pub prod_billable: i64,
    pub trusted_billable: i64,
    pub bot: i64,
    pub staging: i64,
    pub diagnostic: i64,
}

/// Composite codec for `public.ingest_outcome_report` (3-06). Same closed
/// `sqlx::Type` exception as the quota mirror inputs above.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "public.ingest_outcome_hourly_input")]
pub(crate) struct IngestOutcomeHourlyInput {
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub source_class: String,
    pub hour_utc: DateTime<Utc>,
    pub outcome: String,
    pub events: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "public.ingest_outcome_last_input")]
pub(crate) struct IngestOutcomeLastInput {
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub source_class: String,
    pub last_accepted_at: Option<DateTime<Utc>>,
    pub last_rejected_at: Option<DateTime<Utc>>,
    pub last_reject_code: Option<String>,
}

/// Composite codec for `public.sdk_seen_report` (3-06 S6).
#[derive(Clone, Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "public.sdk_seen_input")]
pub(crate) struct SdkSeenInput {
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub source_class: String,
    pub sdk_name: String,
    pub major: i16,
    pub minor: i16,
    pub patch: i16,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Organization {
    pub state: State,
    pub projects: Vec<Project>,
    pub grid: Vec<i64>,
}
#[derive(Default)]
pub(crate) struct Batch {
    pub states: Vec<State>,
    pub projects: Vec<Project>,
}

/// Never split an organization: an epoch replacement must arrive complete.
pub(crate) fn batches(rows: Vec<Organization>) -> Result<Vec<Batch>, &'static str> {
    let mut output = Vec::new();
    let mut batch = Batch::default();
    for row in rows {
        if row.projects.len() > MAX_PROJECTS {
            return Err("organization_oversize");
        }
        if batch.states.len() == MAX_STATES
            || batch.projects.len() + row.projects.len() > MAX_PROJECTS
        {
            output.push(batch);
            batch = Batch::default();
        }
        batch.states.push(row.state);
        batch.projects.extend(row.projects);
    }
    // Even an unchanged snapshot calls the function with empty typed arrays.
    if !batch.states.is_empty() || output.is_empty() {
        output.push(batch);
    }
    Ok(output)
}

pub(crate) fn stops(grid: &[i64], limits: QuotaLimits) -> Vec<String> {
    let cell = |e: usize, s: usize, b: usize| i128::from(grid[e * 6 + s * 3 + b]);
    let production = cell(0, 0, 0) + cell(0, 1, 0);
    let staging = cell(1, 0, 0) + cell(1, 0, 1) + cell(1, 1, 0) + cell(1, 1, 1);
    [
        (
            "stopped",
            quota_stopped(production, limits.stop_point(false, false)),
        ),
        (
            "trusted_stopped",
            quota_stopped(production, limits.stop_point(true, false)),
        ),
        (
            "staging_stopped",
            quota_stopped(staging, limits.stop_point(false, true)),
        ),
    ]
    .into_iter()
    .filter(|(_, stopped)| *stopped)
    .map(|(name, _)| name.to_owned())
    .collect()
}

/// One statement sees the published grid, its publication stamp and per-project
/// accounting together. The leader cannot start another cycle during this read.
pub(crate) async fn snapshot(
    connection: &mut PgConnection,
    windows: &[QuotaWindow],
) -> Result<(Vec<Organization>, u64), Error> {
    let exists: bool =
        sqlx::query("SELECT EXISTS(SELECT FROM journal.budget_snapshot WHERE scope='global')")
            .fetch_one(&mut *connection)
            .await?
            .try_get(0)?;
    if !exists {
        return Err(Error::RowNotFound);
    }
    let organizations: Vec<_> = windows.iter().map(|w| w.organization_id).collect();
    let starts: Vec<_> = windows.iter().map(|w| w.start).collect();
    let ends: Vec<_> = windows.iter().map(|w| w.end).collect();
    let rows = sqlx::query("WITH windows AS MATERIALIZED (SELECT w.organization_id,w.start_at,w.end_at,g.written_at,coalesce(g.seeded_epoch,g.counted_epoch) AS epoch FROM unnest($1::uuid[],$2::timestamptz[],$3::timestamptz[]) w(organization_id,start_at,end_at) CROSS JOIN journal.budget_snapshot g WHERE g.scope='global' AND w.start_at<=g.written_at), grids AS MATERIALIZED (SELECT w.organization_id,w.start_at,w.end_at,w.written_at,w.epoch,array_agg(q.window_count ORDER BY q.env_kind,q.source_class,q.bill_class) AS grid FROM windows w JOIN journal.budget_snapshot q ON q.scope='quota' AND q.organization_id=w.organization_id AND q.written_at=w.written_at AND q.window_start=w.start_at GROUP BY 1,2,3,4,5 HAVING count(*)=12), projects AS (SELECT w.organization_id,q.project_id,coalesce(sum(q.count) FILTER (WHERE q.env_kind=1 AND q.bill_class IN (1,2)),0)::text AS accepted,coalesce(sum(q.count) FILTER (WHERE q.env_kind=1 AND q.bill_class=1),0)::text AS billable,coalesce(sum(q.count) FILTER (WHERE q.env_kind=1 AND q.bill_class=1 AND q.source_class=2),0)::text AS trusted,coalesce(sum(q.count) FILTER (WHERE q.env_kind=1 AND q.bill_class=2),0)::text AS bot,coalesce(sum(q.count) FILTER (WHERE q.env_kind=2),0)::text AS staging,coalesce(sum(q.count) FILTER (WHERE q.env_kind=1 AND q.bill_class=3),0)::text AS diagnostic FROM grids w JOIN journal.quota_usage q ON q.organization_id=w.organization_id AND q.hour_utc>=w.start_at AND q.hour_utc<=w.written_at AND q.hour_utc<w.end_at GROUP BY 1,2) SELECT w.organization_id,w.start_at,w.epoch,w.grid,p.project_id,p.accepted,p.billable,p.trusted,p.bot,p.staging,p.diagnostic FROM grids w LEFT JOIN projects p USING(organization_id) ORDER BY w.organization_id,p.project_id")
        .bind(organizations).bind(starts).bind(ends).fetch_all(connection).await?;
    let mut previous = None;
    let rows = rows.into_iter().map(|row| {
        let organization_id = row.try_get(0)?;
        let grid = if previous == Some(organization_id) {
            Vec::new()
        } else {
            row.try_get(3)?
        };
        previous = Some(organization_id);
        let project_id: Option<Uuid> = row.try_get(4)?;
        let counts = if project_id.is_some() {
            [
                row.try_get(5)?,
                row.try_get(6)?,
                row.try_get(7)?,
                row.try_get(8)?,
                row.try_get(9)?,
                row.try_get(10)?,
            ]
        } else {
            std::array::from_fn(|_| "0".to_owned())
        };
        Ok(ProjectionRow {
            organization_id,
            window_start: row.try_get(1)?,
            seeded_epoch: row.try_get(2)?,
            grid,
            project_id,
            counts,
        })
    });
    project_snapshot(rows)
}

struct ProjectionRow {
    organization_id: Uuid,
    window_start: DateTime<Utc>,
    seeded_epoch: i32,
    grid: Vec<i64>,
    project_id: Option<Uuid>,
    counts: [String; 6],
}

fn project_snapshot(
    rows: impl IntoIterator<Item = Result<ProjectionRow, Error>>,
) -> Result<(Vec<Organization>, u64), Error> {
    let mut output: Vec<Organization> = Vec::new();
    let mut rejected = std::collections::BTreeSet::new();
    for row in rows {
        let row = row?;
        let organization_id = row.organization_id;
        if output
            .last()
            .is_none_or(|o| o.state.organization_id != organization_id)
        {
            output.push(Organization {
                state: State {
                    organization_id,
                    window_start: row.window_start,
                    seeded_epoch: row.seeded_epoch,
                    stop_state: Vec::new(),
                },
                projects: Vec::new(),
                grid: row.grid,
            });
        }
        let org = output.last_mut().expect("organization");
        if let Some(project_id) = row.project_id {
            let Some(counts) = project_counts(&row.counts)? else {
                rejected.insert(organization_id);
                continue;
            };
            org.projects.push(Project {
                organization_id,
                window_start: org.state.window_start,
                project_id,
                prod_accepted: counts[0],
                prod_billable: counts[1],
                trusted_billable: counts[2],
                bot: counts[3],
                staging: counts[4],
                diagnostic: counts[5],
            });
        }
    }
    Ok(retain_valid_organizations(output, rejected))
}

fn retain_valid_organizations(
    mut output: Vec<Organization>,
    mut rejected: std::collections::BTreeSet<Uuid>,
) -> (Vec<Organization>, u64) {
    output.retain(|org| {
        if rejected.contains(&org.state.organization_id) || !organization_counts_fit(&org.projects)
        {
            rejected.insert(org.state.organization_id);
            false
        } else {
            true
        }
    });
    (output, rejected.len() as u64)
}

fn project_counts(counts: &[String; 6]) -> Result<Option<[i64; 6]>, Error> {
    let mut result = [0; 6];
    for (target, value) in result.iter_mut().zip(counts) {
        match value.parse::<i64>() {
            Ok(value) => *target = value,
            Err(error)
                if matches!(
                    error.kind(),
                    std::num::IntErrorKind::PosOverflow | std::num::IntErrorKind::NegOverflow
                ) =>
            {
                return Ok(None);
            }
            Err(_) => return Err(Error::RowNotFound),
        }
    }
    Ok(Some(result))
}

fn organization_counts_fit(projects: &[Project]) -> bool {
    let mut totals = [0i128; 6];
    for project in projects {
        for (total, count) in totals.iter_mut().zip([
            project.prod_accepted,
            project.prod_billable,
            project.trusted_billable,
            project.bot,
            project.staging,
            project.diagnostic,
        ]) {
            *total += i128::from(count);
        }
    }
    totals.into_iter().all(|total| i64::try_from(total).is_ok())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    pub(crate) fn organization(id: u128, projects: usize) -> Organization {
        let state = State {
            organization_id: Uuid::from_u128(id),
            window_start: DateTime::from_timestamp(0, 0).unwrap(),
            stop_state: Vec::new(),
            seeded_epoch: 1,
        };
        Organization {
            projects: (0..projects)
                .map(|p| Project {
                    organization_id: state.organization_id,
                    window_start: state.window_start,
                    project_id: Uuid::from_u128(p as u128),
                    prod_accepted: 1,
                    prod_billable: 1,
                    trusted_billable: 0,
                    bot: 0,
                    staging: 0,
                    diagnostic: 0,
                })
                .collect(),
            state,
            grid: vec![0; 12],
        }
    }
    pub(crate) fn overflowing_projection_fixture() -> (Vec<Organization>, u64) {
        let at = DateTime::from_timestamp(0, 0).unwrap();
        let raw = |org, project, billable: String| ProjectionRow {
            organization_id: Uuid::from_u128(org),
            window_start: at,
            seeded_epoch: 1,
            grid: vec![0; 12],
            project_id: Some(Uuid::from_u128(project)),
            counts: [
                billable.clone(),
                billable,
                "0".into(),
                "0".into(),
                "0".into(),
                "0".into(),
            ],
        };
        project_snapshot(
            [
                raw(1, 1, (i128::from(i64::MAX) + 1).to_string()),
                raw(1, 2, "1".into()),
                raw(2, 3, "1".into()),
            ]
            .map(Ok),
        )
        .unwrap()
    }

    #[test]
    fn overflowing_project_and_organization_are_rejected_without_losing_healthy_rows() {
        let mut counts = std::array::from_fn(|_| "0".to_owned());
        counts[1] = (i128::from(i64::MAX) + 1).to_string();
        assert_eq!(project_counts(&counts).unwrap(), None);
        let mut org = organization(1, 2);
        org.projects[0].prod_billable = i64::MAX;
        assert!(!organization_counts_fit(&org.projects));
        org.projects[1].prod_billable = -1;
        assert!(organization_counts_fit(&org.projects));
        let healthy = organization(2, 1);
        assert!(organization_counts_fit(&healthy.projects));
        let (kept, skipped) =
            retain_valid_organizations(vec![org, healthy.clone()], [Uuid::from_u128(1)].into());
        assert_eq!(kept, vec![healthy.clone()]);
        assert_eq!(
            skipped, 1,
            "one overflowing project removes all siblings of its organization"
        );
        let mut org = organization(3, 2);
        org.projects[0].prod_billable = i64::MAX;
        let (kept, skipped) =
            retain_valid_organizations(vec![org, healthy.clone()], Default::default());
        assert_eq!(kept, vec![healthy]);
        assert_eq!(
            skipped, 1,
            "cross-project organization sum must also fit CP bigint"
        );
    }

    fn state_sizes(batches: &[Batch]) -> Vec<usize> {
        batches.iter().map(|b| b.states.len()).collect()
    }

    fn project_sizes(batches: &[Batch]) -> Vec<usize> {
        batches.iter().map(|b| b.projects.len()).collect()
    }

    /// Every input organization is in exactly one batch, in input order.
    fn assert_each_once_in_order(batches: &[Batch], count: usize) {
        let ids: Vec<_> = batches
            .iter()
            .flat_map(|b| b.states.iter().map(|s| s.organization_id.as_u128()))
            .collect();
        assert_eq!(ids, (0..count as u128).collect::<Vec<_>>());
        for batch in batches {
            assert!(batch.states.len() <= MAX_STATES);
            assert!(batch.projects.len() <= MAX_PROJECTS);
            assert!(
                batch.projects.iter().all(|p| batch
                    .states
                    .iter()
                    .any(|s| s.organization_id == p.organization_id)),
                "an organization is never split from its projects"
            );
        }
    }

    #[test]
    fn limits_match_the_quota_state_upsert_cardinality_check() {
        // Migration 202701010001_quota_mirror_batch_half rejects more than
        // 1250 states or 2500 projects with 22023; a one-sided edit fails here.
        assert_eq!((MAX_STATES, MAX_PROJECTS), (1_250, 2_500));
    }

    #[test]
    fn state_boundaries_carry_the_remainder_into_further_batches() {
        let heartbeat = batches(Vec::new()).unwrap();
        assert_eq!(heartbeat.len(), 1);
        assert!(heartbeat[0].states.is_empty() && heartbeat[0].projects.is_empty());
        for (count, expected) in [
            (MAX_STATES, vec![MAX_STATES]),
            (MAX_STATES + 1, vec![MAX_STATES, 1]),
            (2 * MAX_STATES + 1, vec![MAX_STATES, MAX_STATES, 1]),
        ] {
            let split =
                batches((0..count as u128).map(|id| organization(id, 0)).collect()).unwrap();
            assert_eq!(state_sizes(&split), expected, "{count} organizations");
            assert_each_once_in_order(&split, count);
        }
    }

    #[test]
    fn project_limit_binds_before_states_and_keeps_whole_organizations() {
        // 13 x 200 = 2600 projects: the project limit binds long before 1250 states.
        let split = batches((0..13).map(|id| organization(id, 200)).collect()).unwrap();
        assert_eq!(state_sizes(&split), vec![12, 1]);
        assert_eq!(project_sizes(&split), vec![2_400, 200]);
        assert_each_once_in_order(&split, 13);
        let split = batches(vec![
            organization(0, MAX_PROJECTS - 100),
            organization(1, 100),
            organization(2, MAX_PROJECTS - 200),
        ])
        .unwrap();
        assert_eq!(
            project_sizes(&split),
            vec![MAX_PROJECTS, MAX_PROJECTS - 200]
        );
        assert_eq!(state_sizes(&split), vec![2, 1]);
        assert_each_once_in_order(&split, 3);
        let single = batches(vec![organization(0, MAX_PROJECTS)]).unwrap();
        assert_eq!(project_sizes(&single), vec![MAX_PROJECTS]);
        assert_eq!(
            batches(vec![organization(0, MAX_PROJECTS + 1)]).err(),
            Some("organization_oversize")
        );
    }
    #[test]
    fn stop_flags_use_total_billable_and_staging_excludes_diagnostics() {
        let limits = QuotaLimits {
            included_events: 100_000,
            stop_point_pct: 120,
            trusted_stop_pct: Some(150),
            tolerance: 20_000,
            staging_limit: 10_000,
            window_credit: 0,
            trial: false,
        };
        let mut grid = vec![0; 12];
        grid[0] = 150_000;
        grid[8] = 1_000_000;
        assert_eq!(stops(&grid, limits), vec!["stopped", "trusted_stopped"]);
        grid[6] = 10_000;
        assert_eq!(
            stops(&grid, limits),
            vec!["stopped", "trusted_stopped", "staging_stopped"]
        );
        grid[0] = -5;
        assert_eq!(stops(&grid, limits), vec!["staging_stopped"]);
    }
}

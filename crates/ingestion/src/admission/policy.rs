//! Nominal ADR-0004 table and the rolling diagnostic-hour bound.
use super::{Key, Refusal, State, bucket::Limit, nominal};
use crate::{
    http::{EntitlementState, Resolved, Scope},
    journal::EnvKind,
};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;
pub(super) fn specifications(
    resolved: &Resolved,
    diagnostic: bool,
    limited: bool,
    n_live: Option<u64>,
) -> Vec<(Key, Limit, Scope)> {
    let tenant = &resolved.tenant;
    let trial = matches!(resolved.plan.state, EntitlementState::Trial { .. });
    let project = if trial {
        nominal::PROJECT_TRIAL
    } else {
        nominal::PROJECT_PAID
    };
    let organization = if limited {
        nominal::KEY_SHARE
    } else if trial {
        nominal::ORGANIZATION_TRIAL
    } else {
        nominal::ORGANIZATION_PAID
    };
    let mut specs = vec![
        (
            Key::Project(tenant.project_id),
            project.limit(n_live),
            Scope::Project,
        ),
        (
            Key::Organization(tenant.organization_id),
            organization.limit(n_live),
            Scope::Organization,
        ),
    ];
    if tenant.env_kind == EnvKind::Staging {
        specs.push((
            Key::Staging(tenant.environment_id),
            nominal::STAGING.limit(n_live),
            Scope::Environment,
        ));
        specs.push((
            Key::OrganizationStaging(tenant.organization_id),
            nominal::ORGANIZATION_STAGING.limit(n_live),
            Scope::Environment,
        ));
    }
    if diagnostic {
        specs.push((
            Key::Diagnostic(tenant.project_id),
            nominal::DIAGNOSTIC.limit(n_live),
            Scope::Project,
        ));
    }
    specs
}
pub(super) fn check_hour(
    state: &State,
    project: Uuid,
    count: usize,
    n_live: Option<u64>,
    now: Instant,
) -> Result<(), Refusal> {
    let used: usize = state
        .diagnostics
        .get(&project)
        .into_iter()
        .flatten()
        .filter(|(at, _)| now.saturating_duration_since(*at) < Duration::from_secs(3600))
        .map(|(_, count)| count)
        .sum();
    let limit = nominal::DIAGNOSTIC_HOUR.limit(n_live).capacity.floor() as usize;
    if used.saturating_add(count) <= limit {
        return Ok(());
    }
    let mut excess = used.saturating_add(count).saturating_sub(limit);
    let retry = state
        .diagnostics
        .get(&project)
        .into_iter()
        .flatten()
        .filter(|(at, _)| now.saturating_duration_since(*at) < Duration::from_secs(3600))
        .find_map(|(at, count)| {
            excess = excess.saturating_sub(*count);
            (excess == 0)
                .then(|| (3600.0 - now.saturating_duration_since(*at).as_secs_f64()).ceil() as u16)
        })
        .unwrap_or(60)
        .clamp(1, 60);
    Err(Refusal {
        scope: Scope::Project,
        retry_after: retry,
    })
}

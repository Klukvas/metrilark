//! Operator commands on organizations, under the operator login only: the
//! ingestion probe and the plan of an existing organization.
use crate::{explicit_uuid, failover, output, settings};
use chrono::SecondsFormat;
use metrilark_core::telemetry::{self, LogFormat};
use metrilark_ops::org_plan::{self, SetPlanError, SetPlanOutcome};
use metrilark_ops::probe_org::{self, ProbeError};

pub(super) fn internal_create(owner: &str) -> Result<(), &'static str> {
    let owner = explicit_uuid(owner)?;
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let settings = settings::load_operator()?;
    let probe = failover::block_on(async {
        let pool = metrilark_storage::postgres::lazy_pool(&settings, "operator_db")
            .map_err(|_| "operator_credentials_invalid")?;
        let result = probe_org::internal_create(&pool, owner).await;
        pool.close().await;
        result.map_err(|error| match error {
            ProbeError::OwnerNotActive => "probe_owner_not_active",
            ProbeError::Conflict => "probe_organization_conflict",
            ProbeError::Identifier => "probe_identifier_unavailable",
            ProbeError::Database => "probe_database_error",
        })
    })?;
    output(&format!(
        "organization={} project={} environment={} public_id={}\n",
        probe.organization, probe.project, probe.environment, probe.public_id
    ))
}

/// `org set-plan --org <uuid> --plan internal --reason <text>`. Paid plans
/// come from the provider and a trial from the first project, so `internal` is
/// the only plan an operator assigns.
pub(super) fn set_plan(organization: &str, plan: &str, reason: &str) -> Result<(), &'static str> {
    let organization = explicit_uuid(organization)?;
    if plan != "internal" {
        return Err("plan_not_supported");
    }
    if !org_plan::valid_reason(reason) {
        return Err("invalid_arguments");
    }
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let settings = settings::load_operator()?;
    let outcome = failover::block_on(async {
        let pool = metrilark_storage::postgres::lazy_pool(&settings, "operator_db")
            .map_err(|_| "operator_credentials_invalid")?;
        let result = org_plan::set_internal(&pool, organization, reason).await;
        pool.close().await;
        result.map_err(|error| set_plan_code(&error))
    })?;
    match outcome {
        SetPlanOutcome::Changed {
            previous,
            version,
            effective_from,
        } => output(&format!(
            "organization plan set: from={previous} to=internal version={version} effective_from={}\n",
            effective_from.to_rfc3339_opts(SecondsFormat::Secs, true)
        )),
        SetPlanOutcome::AlreadyInternal => {
            output("organization plan already internal: nothing changed\n")
        }
    }
}

fn set_plan_code(error: &SetPlanError) -> &'static str {
    match error {
        SetPlanError::InvalidInput => "invalid_arguments",
        SetPlanError::OrganizationNotFound => "organization_not_found",
        SetPlanError::OrganizationNotActive => "organization_not_active",
        SetPlanError::NoPlan => "organization_has_no_plan",
        SetPlanError::PaidPlan => "organization_has_paid_plan",
        SetPlanError::Concurrent => "plan_changed_concurrently",
        SetPlanError::Db("db_permission_denied") => "operator_permission_denied",
        SetPlanError::Db(_) => "org_set_plan_failed",
    }
}

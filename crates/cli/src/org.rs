//! Provision the ingestion probe using the operator login only.
use crate::{explicit_uuid, failover, output, settings};
use metrilark_core::telemetry::{self, LogFormat};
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

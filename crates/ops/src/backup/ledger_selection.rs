//! The ledger part of step 2. Only a fresh catalog read can make a
//! selection. A decoded preview, a bare id and an arbitrary Plan cannot.
//! This is an in-process observation, not a durable recovery certificate.
use super::{
    DateTime, INVALID, LedgerCopy, ManifestHistory, ManifestSink, Plan, Store, UNAVAILABLE, Utc,
};
use crate::backup::plan::{choose, read_points};
use metrilark_storage::backup_store::VersionedSource;

#[derive(Debug)]
pub struct PlannedLedger(LedgerCopy);

async fn choice(
    evidence: &(impl ManifestHistory + ManifestSink),
    at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Plan, &'static str> {
    let points = read_points(evidence, Store::Ledger).await?;
    let plan = choose(&points, at, now);
    let point = plan.ledger.as_ref().ok_or(UNAVAILABLE)?;
    if points
        .iter()
        .filter(|p| p.backup_id == point.backup_id)
        .count()
        != 1
    {
        return Err(INVALID);
    }
    Ok(plan)
}

impl PlannedLedger {
    /// Fix the target once. Re-read the catalog after checking the exact
    /// retained versions. A concurrent change of winner aborts selection.
    pub async fn select(
        evidence: &(impl ManifestHistory + ManifestSink),
        versions: &dyn VersionedSource,
        at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<Self, &'static str> {
        if at > now {
            return Err(INVALID);
        }
        let plan = choice(evidence, at, now).await?;
        let copy = LedgerCopy::read(evidence, &plan, now).await?;
        copy.verify_versions(versions).await?;
        let current = choice(evidence, at, now).await?;
        if current.ledger != plan.ledger
            || LedgerCopy::read(evidence, &current, now).await?.pin() != copy.pin()
        {
            return Err("manifest_changed");
        }
        Ok(Self(copy))
    }

    pub fn copy(&self) -> &LedgerCopy {
        &self.0
    }
}

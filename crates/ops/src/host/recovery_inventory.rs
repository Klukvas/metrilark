//! The node receives only the inventory needed to bind a checked pair.
//! Dataset, activation, hour range, cursor and status are not request knobs.
use crate::restore::{
    cp_restore::ledger::archive_record::Usage, verify::ledger::transport::Inventory,
};
use chrono::NaiveDate;
use metrilark_ingestion::budget_sampler::seed::{Closed, Operation};
use metrilark_metering::{
    ExclusionSpan, HourlyEvidenceRequest, NotApplicable, OrganizationScope, OriginIdentity,
    WindowConsistency,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    pub scope: [u8; 32],
    from: NaiveDate,
    through: NaiveDate,
    archive: BTreeMap<NaiveDate, [u8; 32]>,
    sealed: Vec<Value>,
    organizations: BTreeSet<Uuid>,
    exclusions: Vec<Span>,
}

use crate::restore::services::inventory::{Reason, Span};

impl Manifest {
    pub(super) fn bytes(&self) -> Result<Vec<u8>, Closed> {
        self.check()?;
        let bytes = serde_json::to_vec(self).map_err(|_| Closed::Envelope)?;
        if bytes.len() > crate::restore::services::frame::LIMIT - 16 * 1024 {
            return Err(Closed::Cap);
        }
        Ok(bytes)
    }

    pub(super) fn pin(&self) -> Result<[u8; 32], Closed> {
        metrilark_ingestion::budget_sampler::seed::sink_actor::SeedStore::hours_manifest_pin(
            &self.bytes()?,
        )
    }

    pub(super) fn decode(bytes: &[u8], scope: [u8; 32]) -> Result<Self, Closed> {
        let value: Self = serde_json::from_slice(bytes).map_err(|_| Closed::Envelope)?;
        if value.scope != scope || value.bytes()? != bytes {
            return Err(Closed::Conflict);
        }
        Ok(value)
    }

    pub(super) fn take(input: &Inventory, op: &Operation, status: Uuid) -> Result<Self, Closed> {
        let result = Self {
            scope: input.scope_pin,
            from: input.archive_from,
            through: input.archive_through,
            archive: input.archive_digests.clone(),
            sealed: input.sealed_usage.clone(),
            organizations: input.organizations.clone(),
            exclusions: input.exclusions.iter().map(Span::from).collect(),
        };
        let expected = result.inventory(op, status)?;
        if expected.request != input.request
            || expected.window != input.window
            || expected.required_cut != input.required_cut
            || expected.exclusions != input.exclusions
        {
            return Err(Closed::Conflict);
        }
        Ok(result)
    }

    pub(super) fn check(&self) -> Result<(), Closed> {
        if self.scope == [0; 32]
            || self.organizations.is_empty()
            || self.organizations.iter().any(Uuid::is_nil)
            || self.archive.keys().next() != Some(&self.from)
            || self.archive.keys().next_back() != Some(&self.through)
            || self.archive.len() as i64 != (self.through - self.from).num_days() + 1
            || self.archive.values().any(|d| *d == [0; 32])
            || self.exclusions.iter().any(|s| {
                s.through < s.from
                    || s.project.is_some_and(|id| id.is_nil())
                    || s.organization.is_some_and(|id| id.is_nil())
                    || (!matches!(s.reason, Reason::Ledger)
                        && s.organization.is_none()
                        && s.project.is_none())
            })
        {
            return Err(Closed::Coverage);
        }
        let mut keys = BTreeSet::new();
        for row in &self.sealed {
            let (key, _) = Usage::parse(row).ok_or(Closed::Envelope)?;
            if row.as_object().is_none_or(|o| o.len() != 8)
                || !self.archive.contains_key(&key.hour_utc.date_naive())
                || !keys.insert(key)
            {
                return Err(Closed::Conflict);
            }
        }
        Ok(())
    }

    pub(super) fn inventory(&self, op: &Operation, status: Uuid) -> Result<Inventory, Closed> {
        self.check()?;
        let cut = op.source.frozen_cut;
        if op.live_window_reference(cut)? != Some(status) {
            return Err(Closed::Conflict);
        }
        let active = OriginIdentity {
            dataset_id: op.target.dataset_id,
            activation_id: op.target.activation_id,
            epoch: op.target.epoch,
        };
        let request = HourlyEvidenceRequest {
            operation_id: op.operation_id,
            dataset_id: active.dataset_id,
            activation_id: active.activation_id,
            epoch: active.epoch,
            organization_scope: OrganizationScope::All,
            from_hour: op.scope.from_hour,
            to_hour: op.scope.to_hour,
        };
        let window = WindowConsistency::NotApplicable(NotApplicable {
            restore_operation_id: op.operation_id,
            status_receipt_id: status,
            active,
            source_identity_matches: true,
            current_identity_matches: true,
            no_new_seed_operation: true,
            organization_scope: OrganizationScope::All,
        });
        let result = Inventory {
            request,
            window,
            scope_pin: self.scope,
            required_cut: cut
                .position
                .map(|p| crate::restore::core::adjudication::Position {
                    txid: p.txid,
                    seq: p.seq,
                }),
            archive_from: self.from,
            archive_through: self.through,
            archive_digests: self.archive.clone(),
            organizations: self.organizations.clone(),
            sealed_usage: self.sealed.clone(),
            exclusions: self.exclusions.iter().map(ExclusionSpan::from).collect(),
        };
        let (_, actual) = result.challenge(result.required_cut)?;
        if actual != cut {
            return Err(Closed::Conflict);
        }
        Ok(result)
    }
}

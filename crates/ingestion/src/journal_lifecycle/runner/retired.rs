//! Retired-kid evidence checks kept separate from scheduler passes.
use super::{Lifecycle, LifecycleError};
use crate::journal_lifecycle::kid::{self, KidCut, Measured, RetiredKidEvidence};
use crate::journal_lifecycle::{LifecycleEvent, sql};
use chrono::{DateTime, Utc};

impl Lifecycle {
    /// Retired-kid cut on the primary (evidence from the keyring owner, 2-02).
    pub async fn retired_kid_cut(
        &mut self,
        evidence: &RetiredKidEvidence,
    ) -> Result<(KidCut, Measured), LifecycleError> {
        self.ensure_leader().await?;
        let inflight =
            match sql::writer_horizon(&self.pools.primary, evidence.writers_confirmed_at).await {
                Ok(proven) => proven,
                Err(error) if sql::sqlstate(&error).as_deref() == Some("MR002") => false,
                Err(error) => return Err(LifecycleError::sql("writer_horizon")(error)),
            };
        let catalog = self.discover().await?;
        let mut max_accepted_at: Option<DateTime<Utc>> = None;
        for (parent, business) in [("dedup_event_key", false), ("dedup_business_key", true)] {
            let hours: Vec<DateTime<Utc>> = catalog.hours(parent).into_iter().rev().collect();
            for hour in hours {
                let found = sql::kid_max(&self.pools.primary, business, evidence.kid, hour)
                    .await
                    .map_err(LifecycleError::sql("kid_max"))?;
                if let Some(at) = found {
                    max_accepted_at = Some(max_accepted_at.map_or(at, |m| m.max(at)));
                    break;
                }
            }
        }
        let measured = Measured {
            inflight_cut_proven: inflight,
            inventory_complete: catalog.foreign.is_empty(),
            max_accepted_at,
        };
        let cut = kid::decide(evidence, &measured);
        let verdict = match cut {
            KidCut::Proven => "proven",
            KidCut::Unknown(_) => "unknown",
            KidCut::Violated => "violated",
        };
        self.emit(LifecycleEvent::KidCut { verdict });
        match cut {
            KidCut::Proven => {}
            KidCut::Unknown(reason) => {
                self.report_incident(None, reason_code(reason), false)
                    .await?;
            }
            KidCut::Violated => {
                self.report_incident(None, "kid_cut_violated", false)
                    .await?;
            }
        }
        Ok((cut, measured))
    }
}

fn reason_code(reason: &'static str) -> &'static str {
    match reason {
        "inflight" => "kid_cut_inflight_unknown",
        "inventory" => "kid_cut_inventory_unknown",
        _ => "kid_cut_unknown",
    }
}

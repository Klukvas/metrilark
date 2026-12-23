//! The two roles of a lifecycle pass (4-07 S19b, decision B). The worker on
//! the host of the active slot is the primary role: it leads (the advisory
//! key of `journal.lifecycle_leader_try`), dispatches, drops, reads back the
//! primary, writes `complete` and every deadline incident. The worker on the
//! host of the standby slot is the standby role: for each round that waits
//! only for the standby it runs the same standby readback as the leader
//! would, locally, and records it through `journal.readback_append` under
//! the same `journal_maint`. It takes no key: that function locks the
//! manifest, refuses the active slot and a replay below the fence. Beyond the
//! standby record the role writes only what the same readback writes on the
//! leader: the incident of a wrong answer or of a replay that never reached
//! the fence, each recorded once per round. After a
//! promote the roles follow the journal's `active_slot`, read every pass.
use super::actor::Node;
use super::events::LifecycleEvent;
use super::round::RoundOutcome;
use super::runner::{Lifecycle, LifecycleError};
use super::schedule;
use super::sql;
use crate::journal_readback::ActorPhase;
use uuid::Uuid;

/// Which roles this host plays in the current pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Roles {
    pub primary: bool,
    pub standby: bool,
}

impl Lifecycle {
    /// The roles of this host now; an unreadable active slot plays neither.
    pub async fn roles_here(&mut self) -> Roles {
        let primary = self.primary_actor.runs_here(Node::Primary).await;
        let standby = self.standby_actor.runs_here(Node::Standby).await;
        match (primary, standby) {
            (Ok(primary), Ok(standby)) => Roles { primary, standby },
            _ => {
                self.emit(LifecycleEvent::StepFailed {
                    step: "active_slot",
                    sqlstate: None,
                });
                Roles::default()
            }
        }
    }

    /// The standby role of one pass: the standby readback of every round
    /// waiting only for it, oldest operation first. A round error stays a
    /// `StepFailed` event and the walk goes on.
    pub async fn tick_standby(&mut self) -> Result<Vec<(Uuid, RoundOutcome)>, LifecycleError> {
        let meta = sql::meta(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("meta"))?;
        if !meta.active {
            return Err(LifecycleError::NotActive);
        }
        let open = sql::open_operations(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("open_operations"))?;
        let mut confirmed = Vec::new();
        for (operation_id, captured_at) in open {
            let Some(hour) = schedule::event_hour_of(meta.dataset_id, operation_id, captured_at)
            else {
                continue;
            };
            match self.confirm_here(operation_id, hour).await {
                Ok(Some(outcome)) => confirmed.push((operation_id, outcome)),
                Ok(None) => {}
                Err(error) => self.emit(LifecycleEvent::StepFailed {
                    step: "standby_role",
                    sqlstate: sql_state(&error),
                }),
            }
        }
        Ok(confirmed)
    }

    async fn confirm_here(
        &mut self,
        operation_id: Uuid,
        hour: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<RoundOutcome>, LifecycleError> {
        let observed = self.observe(operation_id, hour).await?;
        let waits = observed
            .view
            .captured
            .is_some_and(|(_, recorded)| recorded.awaits_standby_only());
        if !waits {
            return Ok(None);
        }
        let outcome = self
            .readback(operation_id, &observed, ActorPhase::Standby)
            .await?;
        // `None`: the standby record passed; `complete` is the leader's.
        Ok(Some(
            outcome.unwrap_or(RoundOutcome::Unfinished("standby_recorded")),
        ))
    }
}

fn sql_state(error: &LifecycleError) -> Option<String> {
    match error {
        LifecycleError::Sql { sqlstate, .. } => sqlstate.clone(),
        _ => None,
    }
}

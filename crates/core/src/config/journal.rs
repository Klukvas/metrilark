//! Journal job settings: the budget sampler and maintenance rounds.

use crate::deploy::DeployEnv;
use serde::Deserialize;
use thiserror::Error;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalSamplerSettings {
    pub volume_bytes: Option<String>,
    pub instance_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundsMode {
    Enabled,
    ForwardOnly,
}

/// The journal slots whose PGDATA the host of this worker carries
/// (4-07 S19b): the active one makes it the primary role of the rounds,
/// the other one the standby role. `both` is a host with the two slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalSlots {
    SlotA,
    SlotB,
    Both,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalMaintSettings {
    pub rounds: Option<RoundsMode>,
    /// Required with `rounds = enabled`.
    pub local_slots: Option<LocalSlots>,
}

/// Why the process that runs the journal maintenance cannot take its mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum RoundsRefused {
    #[error(
        "journal_maint.rounds: must be explicitly configured; allowed values: enabled, forward_only"
    )]
    Missing,
    #[error(
        "journal_maint.rounds: forward_only is accepted in development, test and \
         (until the stand's worker runs in the slot containers, 4-14) staging-local only"
    )]
    ForwardOnlyDeployed,
}

impl RoundsRefused {
    /// Static diagnostic of a refused start; never the configured value.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Missing => "journal_maint_rounds_missing",
            Self::ForwardOnlyDeployed => "journal_maint_forward_only_refused",
        }
    }
}

impl JournalMaintSettings {
    /// `forward_only` keeps partitions ahead and never drops a key leaf, so it
    /// is for an environment nobody keeps: development and test, and for now
    /// the local stand ([`DeployEnv::allows_journal_forward_only`]). Unset ENV
    /// has the same development meaning as an ordinary build.
    pub fn rounds(&self, env: Option<DeployEnv>) -> Result<RoundsMode, RoundsRefused> {
        let rounds = self.rounds.ok_or(RoundsRefused::Missing)?;
        let allowed = env.is_some_and(DeployEnv::allows_journal_forward_only)
            || (env.is_none() && !crate::deploy::TEST_HOOKS_COMPILED);
        if rounds == RoundsMode::ForwardOnly && !allowed {
            return Err(RoundsRefused::ForwardOnlyDeployed);
        }
        Ok(rounds)
    }

    /// `forward_only` granted to a deployed environment: the temporary
    /// allowance of `staging-local`, which the worker announces loudly.
    pub fn forward_only_is_temporary(mode: RoundsMode, env: Option<DeployEnv>) -> bool {
        mode == RoundsMode::ForwardOnly && crate::deploy::is_deployed(env)
    }
}

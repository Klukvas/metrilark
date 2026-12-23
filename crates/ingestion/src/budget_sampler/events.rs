//! Closed sampler events, logged through the `tracing` catalogue (4-08 S6):
//! one catalog message per code, the code in `code` and the static fields
//! under `sampler_` names. Values are static codes, numbers and SQLSTATEs
//! only: no organization, project, row content, SQL text, driver message or
//! connection value.
use super::audit::AuditKind;
use super::config::SamplerTimings;
use super::types::AwaitReason;
use super::volume::FreeSource;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SamplerEvent {
    Started {
        timings: SamplerTimings,
        cycle_rows: i64,
        cycle_bytes: i64,
    },
    LeaderAcquired,
    QuotaMirrorFlushed {
        skipped: u64,
    },
    QuotaMirrorFailed {
        reason: &'static str,
    },
    QuotaAnomalyChecked {
        reported: u64,
    },
    QuotaAnomalyFailed {
        reason: &'static str,
    },
    QuotaAnomalyGroupSkipped {
        reason: &'static str,
    },
    /// The hourly cleanup of `journal.quota_usage` of organizations without
    /// a window failed; it is retried on its next turn (2-35).
    QuotaRetentionFailed {
        reason: &'static str,
    },
    /// Seed readiness has stayed blocked for more than five minutes.
    SeedWaitingTooLong,
    /// Organization windows could not be read from the control plane; the
    /// cached ones serve until `quota_cache::MAX_AGE` (stale-if-error horizon
    /// plus one read interval) from the last successful read, then none.
    QuotaWindowsUnavailable {
        reason: &'static str,
    },
    /// The leader connection ended or a statement on it failed unrecoverably:
    /// this instance stopped writing.
    LeaderLost {
        step: &'static str,
    },
    CursorInitialized,
    RecountDone {
        organizations: u64,
        direction: &'static str,
    },
    AwaitingSeed {
        reason: AwaitReason,
    },
    /// `journal_cursor` and `sampler_cursor` have different origins (D4).
    Closed,
    /// The CAS on `sampler_cursor` matched no row: the cycle rolled back.
    CasConflict,
    /// Back-to-back cycles of one tick after a cycle cut by its limits;
    /// `drained` is false when the 20 s bound ended the run first.
    CatchUp {
        cycles: u32,
        drained: bool,
    },
    /// Free-space input changed (guard heartbeat, estimate or none).
    FreeSource {
        source: FreeSource,
    },
    SizeMismatch {
        kind: AuditKind,
        permille: u32,
    },
    StepFailed {
        step: &'static str,
        sqlstate: Option<String>,
    },
    Stopping {
        signal: &'static str,
    },
    Exit {
        code: &'static str,
        invariant: Option<&'static str>,
    },
}

impl SamplerEvent {
    pub fn level(&self) -> &'static str {
        match self {
            Self::FreeSource {
                source: FreeSource::None,
            }
            | Self::QuotaMirrorFailed { .. }
            | Self::QuotaAnomalyFailed { .. }
            | Self::QuotaAnomalyGroupSkipped { .. }
            | Self::QuotaRetentionFailed { .. }
            | Self::SeedWaitingTooLong
            | Self::QuotaWindowsUnavailable { .. }
            | Self::Closed
            | Self::StepFailed { .. }
            | Self::Exit { .. } => "error",
            Self::LeaderLost { .. }
            | Self::AwaitingSeed { .. }
            | Self::CasConflict
            | Self::CatchUp { drained: false, .. }
            | Self::SizeMismatch { .. }
            | Self::FreeSource {
                source: FreeSource::Estimate,
            } => "warn",
            _ => "info",
        }
    }

    pub const fn code(&self) -> &'static str {
        match self {
            Self::QuotaMirrorFlushed { .. } => "budget_sampler_quota_mirror_flushed",
            Self::QuotaMirrorFailed { .. } => "budget_sampler_quota_mirror_failed",
            Self::QuotaAnomalyChecked { .. } => "budget_sampler_quota_anomaly_checked",
            Self::QuotaAnomalyFailed { .. } => "budget_sampler_quota_anomaly_failed",
            Self::QuotaAnomalyGroupSkipped { .. } => "budget_sampler_quota_anomaly_group_skipped",
            Self::QuotaRetentionFailed { .. } => "budget_sampler_quota_retention_failed",
            Self::Started { .. } => "budget_sampler_started",
            Self::SeedWaitingTooLong => "budget_sampler_seed_waiting_too_long",
            Self::QuotaWindowsUnavailable { .. } => "budget_sampler_quota_windows_unavailable",
            Self::LeaderAcquired => "budget_sampler_leader_acquired",
            Self::LeaderLost { .. } => "budget_sampler_leader_lost",
            Self::CursorInitialized => "budget_sampler_cursor_initialized",
            Self::RecountDone { .. } => "budget_sampler_recount_done",
            Self::AwaitingSeed { .. } => "budget_sampler_awaiting_seed",
            Self::Closed => "budget_sampler_closed",
            Self::CasConflict => "budget_sampler_cas_conflict",
            Self::CatchUp { .. } => "budget_sampler_catch_up",
            Self::FreeSource { .. } => "budget_sampler_free_source",
            Self::SizeMismatch { .. } => "budget_sampler_size_mismatch",
            Self::StepFailed { .. } => "budget_sampler_step_failed",
            Self::Stopping { .. } => "budget_sampler_stopping",
            Self::Exit { .. } => "budget_sampler_exit",
        }
    }

    /// Writes the event through `tracing` at its [`level`](Self::level): a
    /// flat table of one catalog message per code. A refusal keeps its own
    /// static code in `reason`, since `code` names the event.
    pub fn log(&self) {
        let code = self.code();
        match self {
            Self::Started {
                timings,
                cycle_rows,
                cycle_bytes,
            } => started(code, timings, *cycle_rows, *cycle_bytes),
            Self::LeaderAcquired => tracing::info!(code, "budget sampler acquired the leader lock"),
            Self::QuotaMirrorFlushed { skipped } => tracing::info!(
                code,
                sampler_skipped = *skipped,
                "budget sampler flushed the quota mirror"
            ),
            Self::QuotaMirrorFailed { reason } => {
                tracing::error!(code, reason = *reason, "budget sampler quota mirror failed")
            }
            Self::QuotaAnomalyChecked { reported } => tracing::info!(
                code,
                sampler_reported = *reported,
                "budget sampler checked quota anomalies"
            ),
            Self::QuotaAnomalyFailed { reason } => tracing::error!(
                code,
                reason = *reason,
                "budget sampler quota anomaly check failed"
            ),
            Self::QuotaAnomalyGroupSkipped { reason } => tracing::error!(
                code,
                reason = *reason,
                "budget sampler skipped a quota anomaly group"
            ),
            Self::QuotaRetentionFailed { reason } => tracing::error!(
                code,
                reason = *reason,
                "budget sampler quota retention failed"
            ),
            Self::SeedWaitingTooLong => {
                tracing::error!(code, "budget sampler waits for the seed too long")
            }
            Self::QuotaWindowsUnavailable { reason } => tracing::error!(
                code,
                reason = *reason,
                "budget sampler cannot read organization windows"
            ),
            Self::LeaderLost { step } => tracing::warn!(
                code,
                sampler_step = *step,
                "budget sampler lost the leader session"
            ),
            Self::CursorInitialized => {
                tracing::info!(code, "budget sampler initialized its cursor")
            }
            Self::RecountDone {
                organizations,
                direction,
            } => tracing::info!(
                code,
                sampler_organizations = *organizations,
                sampler_direction = *direction,
                "budget sampler recount done"
            ),
            Self::AwaitingSeed { reason } => tracing::warn!(
                code,
                reason = reason.code(),
                "budget sampler awaits the seed"
            ),
            Self::Closed => tracing::error!(code, "budget sampler closed; cursor origins differ"),
            Self::CasConflict => tracing::warn!(code, "budget sampler cursor update conflict"),
            Self::CatchUp { cycles, drained } => catch_up(code, *cycles, *drained),
            Self::FreeSource { source } => free_source(code, *source),
            Self::SizeMismatch { kind, permille } => tracing::warn!(
                code,
                sampler_kind = kind.code(),
                sampler_permille = *permille,
                "budget sampler size audit mismatch"
            ),
            Self::StepFailed { step, sqlstate } => {
                let sqlstate = sqlstate.as_deref().filter(|state| is_sqlstate(state));
                tracing::error!(
                    code,
                    sampler_step = *step,
                    sqlstate,
                    "budget sampler step failed"
                );
            }
            Self::Stopping { signal } => {
                tracing::info!(code, sampler_signal = *signal, "budget sampler stopping")
            }
            Self::Exit {
                code: reason,
                invariant,
            } => {
                let invariant = invariant.filter(|name| super::leader::is_session_invariant(name));
                tracing::error!(
                    code,
                    reason = *reason,
                    sampler_invariant = invariant,
                    "budget sampler refused to run"
                );
            }
        }
    }
}

/// A run cut by the 20 s bound before it drained is a warning.
fn catch_up(code: &str, sampler_cycles: u32, sampler_drained: bool) {
    if sampler_drained {
        tracing::info!(
            code,
            sampler_cycles,
            sampler_drained,
            "budget sampler catch-up ended"
        );
    } else {
        tracing::warn!(
            code,
            sampler_cycles,
            sampler_drained,
            "budget sampler catch-up ended"
        );
    }
}

fn started(code: &str, timings: &SamplerTimings, cycle_rows: i64, cycle_bytes: i64) {
    tracing::info!(
        code,
        sampler_cycle_ms = millis(timings.cycle),
        sampler_key_refresh_ms = millis(timings.key_refresh),
        sampler_closed_key_ms = millis(timings.closed_key_every),
        sampler_audit_ms = millis(timings.audit_every),
        sampler_cycle_rows = cycle_rows,
        sampler_cycle_bytes = cycle_bytes,
        "budget sampler started"
    );
}

fn free_source(code: &str, source: FreeSource) {
    let sampler_source = source.code();
    match source {
        FreeSource::None => {
            tracing::error!(
                code,
                sampler_source,
                "budget sampler free space source changed"
            );
        }
        FreeSource::Estimate => {
            tracing::warn!(
                code,
                sampler_source,
                "budget sampler free space source changed"
            );
        }
        FreeSource::Guard => {
            tracing::info!(
                code,
                sampler_source,
                "budget sampler free space source changed"
            );
        }
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn is_sqlstate(value: &str) -> bool {
    value.len() == 5
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
}

#[cfg(test)]
mod tests;

//! Budget verdict laid over a served record (pure: no clock, no I/O).
//!
//! Never cached with the record: the snapshot is re-read every 2 s while a
//! record lives 60 s (360 s stale), so a cached verdict would freeze refusals
//! and turn into `BudgetSnapshotStale` once the record is 30 s old.
use super::budget::Observed;
use crate::budget_sampler::{Lane, Mode, SNAPSHOT_FUTURE_TOLERANCE, SNAPSHOT_MAX_AGE};
use crate::http::{PlanEntitlements, RequestAdmission, Resolved};
use crate::journal::{
    BudgetSnapshot as ContextBudget, Coverage, DurabilityMode, EnvKind, IngestContext, RefusalCode,
    Step6Witness, UnavailableReason,
};
use crate::journal_pg::{BudgetRefusal, Observation, evaluate, signals};
use crate::validation::BATCH_LIMIT;
use chrono::{DateTime, Duration as Signed, Utc};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// ADR-0004 п. 5: the organization key share is full until keys age out; a
/// client retrying sooner than a minute only repeats the refusal.
pub(crate) const KEY_SHARE_RETRY_AFTER: u16 = 60;
const RECORD_BYTES: usize = 1 << 30;
const KEYS: usize = 10_000;

struct Verdict {
    snapshot: ContextBudget,
    refusal: Option<UnavailableReason>,
    key_share_full: bool,
}

/// The record with the verdict of `observed` at `now`.
pub(super) fn overlay(
    record: Resolved,
    observed: &Observed,
    now: DateTime<Utc>,
    delta: &crate::journal_pg::LocalDelta,
    reader: Option<super::budget::BudgetReader>,
) -> Resolved {
    let mut verdict = verdict(
        observed.as_observation(),
        record.tenant.organization_id,
        record.tenant.env_kind,
        now,
    );
    let quota_check = if verdict.refusal.is_none() && record.plan.allows(now) {
        if let Observed::Fresh { snapshot, .. } = observed {
            let check = Arc::new(super::quota::QuotaCheck::new(
                &record,
                snapshot.clone(),
                delta,
                reader,
            ));
            if let Err(reason) = check.stopped() {
                verdict.refusal = Some(reason);
            }
            if matches!(record.plan.state, crate::http::EntitlementState::Internal) {
                None
            } else {
                Some(check)
            }
        } else {
            None
        }
    } else {
        None
    };
    let admission = admission(&record.plan, &verdict, now);
    let step6 = match (admission.and_then(step6), quota_check) {
        (Some(Step6Witness::Admitted { max_new_events }), Some(check)) => {
            Some(Step6Witness::Quota {
                max_new_events,
                check,
            })
        }
        (step6, _) => step6,
    };
    let context = IngestContext {
        budgets: verdict.snapshot,
        step6,
        ..record.context.as_ref().clone()
    };
    Resolved {
        budget_refusal: verdict.refusal,
        admission,
        context: Arc::new(context),
        ..record
    }
}

/// What a loader puts in place of the verdict: a window the writer reads as
/// `BudgetSnapshotMissing`, so a record that escaped [`overlay`] fails closed.
pub(super) fn unverified(now: DateTime<Utc>) -> ContextBudget {
    closed(
        missing_window(now),
        BudgetRefusal::Missing,
        DurabilityMode::Synchronous,
    )
}

fn admission(
    plan: &PlanEntitlements,
    verdict: &Verdict,
    now: DateTime<Utc>,
) -> Option<RequestAdmission> {
    if verdict.key_share_full {
        Some(RequestAdmission::Refused {
            code: RefusalCode::RateLimited,
            retry_after: KEY_SHARE_RETRY_AFTER,
        })
    } else if plan.allows(now) && verdict.refusal.is_none() {
        Some(RequestAdmission::Admitted {
            max_events: BATCH_LIMIT,
        })
    } else {
        None
    }
}

fn step6(admission: RequestAdmission) -> Option<Step6Witness> {
    match admission {
        RequestAdmission::Admitted { max_events } => Some(Step6Witness::Admitted {
            max_new_events: max_events,
        }),
        RequestAdmission::Refused { code, retry_after } => {
            Some(Step6Witness::Refused { code, retry_after })
        }
        RequestAdmission::Unavailable => None,
    }
}

fn verdict(
    observation: Observation<'_>,
    organization: Uuid,
    env_kind: EnvKind,
    now: DateTime<Utc>,
) -> Verdict {
    // The lane the sampler and the worker count this request's rows in.
    let lane = Lane::of(crate::pg_writer::env_kind(env_kind));
    let (durability, key_share_full, open) = match observation {
        Observation::Fresh { snapshot, age_ms } => (
            if snapshot.global.mode == Mode::Degraded {
                DurabilityMode::PublishedDegraded
            } else {
                DurabilityMode::Synchronous
            },
            signals(snapshot, organization).organization_key_full,
            fresh_window(now, age_ms),
        ),
        _ => (DurabilityMode::Synchronous, false, missing_window(now)),
    };
    match evaluate(observation, organization, lane) {
        Ok(()) => Verdict {
            snapshot: ContextBudget {
                coverage: open,
                available_record_bytes: RECORD_BYTES,
                available_event_keys: KEYS,
                available_business_keys: KEYS,
                durability,
            },
            refusal: None,
            key_share_full,
        },
        Err(refusal) => {
            let coverage = match refusal {
                BudgetRefusal::Missing => missing_window(now),
                BudgetRefusal::Stale => stale_window(now),
                _ => open,
            };
            Verdict {
                snapshot: closed(coverage, refusal, durability),
                refusal: Some(reason(refusal)),
                key_share_full: false,
            }
        }
    }
}

fn closed(coverage: Coverage, refusal: BudgetRefusal, durability: DurabilityMode) -> ContextBudget {
    let keys = matches!(refusal, BudgetRefusal::KeyBudget);
    ContextBudget {
        coverage,
        available_record_bytes: if keys { RECORD_BYTES } else { 0 },
        available_event_keys: if keys { 0 } else { KEYS },
        available_business_keys: if keys { 0 } else { KEYS },
        durability,
    }
}

/// The snapshot's own lifetime, not the request's: it was written `age_ms`
/// ago and stays usable until it is 30 s old. The 1 s of clock skew the
/// reader tolerates for a `written_at` ahead of primary opens it earlier.
fn fresh_window(now: DateTime<Utc>, age_ms: u64) -> Coverage {
    let written = now - signed(Duration::from_millis(age_ms));
    Coverage {
        from: written - signed(SNAPSHOT_FUTURE_TOLERANCE),
        until: written + signed(SNAPSHOT_MAX_AGE),
    }
}

/// Starts after `now`: the writer answers `BudgetSnapshotMissing`.
fn missing_window(now: DateTime<Utc>) -> Coverage {
    Coverage {
        from: now + Signed::seconds(1),
        until: now + Signed::seconds(31),
    }
}

/// Ends at `now`: the writer answers `BudgetSnapshotStale`.
fn stale_window(now: DateTime<Utc>) -> Coverage {
    Coverage {
        from: now - Signed::seconds(2),
        until: now,
    }
}

fn signed(duration: Duration) -> Signed {
    Signed::from_std(duration).unwrap_or(Signed::MAX)
}

fn reason(refusal: BudgetRefusal) -> UnavailableReason {
    match refusal {
        BudgetRefusal::Missing => UnavailableReason::BudgetSnapshotMissing,
        BudgetRefusal::Stale => UnavailableReason::BudgetSnapshotStale,
        BudgetRefusal::VolumeLow => UnavailableReason::VolumeLow,
        BudgetRefusal::JournalFull => UnavailableReason::JournalFull,
        BudgetRefusal::KeyBudget => UnavailableReason::KeyBudget,
        BudgetRefusal::HorizonStalledAll => UnavailableReason::HorizonStalledAll,
        BudgetRefusal::OrganizationJournalShare => UnavailableReason::OrganizationJournalShare,
        BudgetRefusal::SideStagingPool => UnavailableReason::SideStagingPool,
        BudgetRefusal::OrganizationSideShare => UnavailableReason::OrganizationSideShare,
    }
}

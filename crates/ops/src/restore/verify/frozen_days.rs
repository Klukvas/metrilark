//! Check 9: `frozen_day_digest` matches ClickHouse on 10 frozen days. The
//! stored row (control plane, `cp_restore`) is set against a digest computed
//! again from `agg_day` and `agg_dim_daily` with the freeze writer's own
//! readers and hash, so a copy of either store from another moment shows.
//! Which days are compared is [`super::frozen_sample`].
use super::Outcome;
use super::frozen_sample::{FrozenExclusions, FrozenSample, FrozenSkips};
use crate::restore::cp_restore::{RestoreReader, StoredDigest};
use clickhouse::Client;
use metrilark_processing::builder::{
    DayTotals, ProjectDay, agg_totals, dim_hash_from_rows, dim_rows,
};
use serde_json::{Value, json};

/// ADR-0008 п. 14: "на 10 замороженных днях".
pub const FROZEN_DAYS: usize = 10;
const CLICKHOUSE_READ: &str = "frozen_digest_clickhouse_read";

/// What ClickHouse gives now for a frozen day; `None` without its `agg_day`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecomputedDigest {
    pub totals: DayTotals,
    pub dim_hash: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestCheck {
    pub stored: StoredDigest,
    pub recomputed: Option<RecomputedDigest>,
    /// Why the dimension hash is not compared (a property key entry of the
    /// project); `None` compares it.
    pub dim_hash_skip: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenDigestEvidence {
    pub seed: String,
    pub days: Vec<DigestCheck>,
    pub skips: FrozenSkips,
}

/// `None` when the day matches.
fn problem(check: &DigestCheck) -> Option<&'static str> {
    let Some(recomputed) = &check.recomputed else {
        return Some("agg_day_missing");
    };
    let stored = &check.stored;
    let totals = DayTotals {
        visitors: stored.visitors,
        visits: stored.visits,
        pageviews: stored.pageviews,
        events: stored.events,
    };
    if recomputed.totals != totals {
        Some("totals_differ")
    } else if check.dim_hash_skip.is_none()
        && recomputed.dim_hash.as_slice() != stored.dim_hash.as_slice()
    {
        Some("dim_hash_differs")
    } else {
        None
    }
}

pub fn frozen_day_digest(evidence: &FrozenDigestEvidence) -> Outcome {
    let mismatched: Vec<Value> = evidence
        .days
        .iter()
        .filter_map(|check| {
            problem(check).map(|problem| {
                json!({
                    "project": check.stored.project_id,
                    "environment": check.stored.environment_id,
                    "day": check.stored.analytic_date.to_string(),
                    "problem": problem,
                })
            })
        })
        .collect();
    let totals_only: Vec<Value> = evidence
        .days
        .iter()
        .filter_map(|check| {
            check.dim_hash_skip.map(|reason| {
                json!({
                    "project": check.stored.project_id,
                    "environment": check.stored.environment_id,
                    "day": check.stored.analytic_date.to_string(),
                    "dim_hash": reason,
                })
            })
        })
        .collect();
    let mut details = json!({
        "seed": evidence.seed,
        "wanted": FROZEN_DAYS,
        "checked": evidence.days.len(),
        "skipped": evidence.skips.to_json(),
        "dim_hash_not_compared": totals_only,
    });
    if mismatched.is_empty() {
        return Outcome::Passed(details);
    }
    details["mismatched"] = Value::Array(mismatched);
    Outcome::Failed {
        code: "frozen_digest_mismatch",
        details,
    }
}

fn day_of(stored: &StoredDigest) -> ProjectDay {
    ProjectDay {
        project_id: stored.project_id,
        environment_id: stored.environment_id,
        analytic_date: stored.analytic_date,
    }
}

/// The [`FROZEN_DAYS`] lowest-ranked digest rows the exclusions leave.
pub async fn choose_frozen_days(
    restore: &RestoreReader,
    seed: &str,
    exclusions: &FrozenExclusions,
) -> Result<(Vec<StoredDigest>, FrozenSkips), &'static str> {
    let mut sample = FrozenSample::new(seed, exclusions);
    restore
        .frozen_digests(|page| sample.visit(page))
        .await
        .map_err(|error| error.0)?;
    Ok(sample.finish())
}

/// The digest inputs as the freeze writer reads them, as `builder`.
async fn recompute(
    builder: &Client,
    day: ProjectDay,
) -> Result<Option<RecomputedDigest>, &'static str> {
    let Some(totals) = agg_totals(builder, day)
        .await
        .map_err(|_| CLICKHOUSE_READ)?
    else {
        return Ok(None);
    };
    let rows = dim_rows(builder, day).await.map_err(|_| CLICKHOUSE_READ)?;
    Ok(Some(RecomputedDigest {
        totals,
        dim_hash: dim_hash_from_rows(rows),
    }))
}

/// Check 9 end to end; a failed read makes it unavailable.
pub async fn run_frozen_day_digest(
    builder: &Client,
    restore: &RestoreReader,
    seed: &str,
    exclusions: &FrozenExclusions,
) -> Outcome {
    match choose_frozen_days(restore, seed, exclusions).await {
        Ok((chosen, skips)) => check_frozen_days(builder, seed, chosen, skips, exclusions).await,
        Err(code) => Outcome::Unavailable { code },
    }
}

/// Check 9 once the stored digests are chosen: the part that recomputes
/// from ClickHouse, so a test can run it without a control plane.
pub async fn check_frozen_days(
    builder: &Client,
    seed: &str,
    chosen: Vec<StoredDigest>,
    skips: FrozenSkips,
    exclusions: &FrozenExclusions,
) -> Outcome {
    let mut days = Vec::with_capacity(chosen.len());
    for stored in chosen {
        let dim_hash_skip = exclusions.dim_hash_skip(stored.project_id);
        match recompute(builder, day_of(&stored)).await {
            Ok(recomputed) => days.push(DigestCheck {
                stored,
                recomputed,
                dim_hash_skip,
            }),
            Err(code) => return Outcome::Unavailable { code },
        }
    }
    frozen_day_digest(&FrozenDigestEvidence {
        seed: seed.to_owned(),
        days,
        skips,
    })
}

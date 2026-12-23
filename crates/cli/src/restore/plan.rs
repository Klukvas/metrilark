//! Read-only restore planning. The optional interval describes archived
//! whole days and is independent of the selected backup time.
use super::{failover, only, output, settings, time};
use chrono::{NaiveDate, Utc};
use metrilark_core::config::LedgerArchiveSettings;
use metrilark_ops::backup::manifest::Store;
use metrilark_ops::backup::plan::{choose, read_points};
use metrilark_ops::restore::cp_restore::ledger::archive_load::{ArchiveLoadError, preview_archive};
use metrilark_storage::backup_store::S3Bucket;
use metrilark_storage::ledger_archive::S3LedgerArchive;
use std::collections::BTreeMap;

fn day(text: &str) -> Result<NaiveDate, &'static str> {
    let date = text.parse::<NaiveDate>().map_err(|_| "invalid_arguments")?;
    if text.len() != 10 || date.to_string() != text || date >= Utc::now().date_naive() {
        return Err("invalid_arguments");
    }
    Ok(date)
}

fn interval(flags: &BTreeMap<&str, &str>) -> Result<Option<(NaiveDate, NaiveDate)>, &'static str> {
    only(flags, &["at", "ledger-from", "ledger-through"])?;
    match (flags.get("ledger-from"), flags.get("ledger-through")) {
        (None, None) => Ok(None),
        (Some(start), Some(end)) => {
            let from = day(start)?;
            let through = day(end)?;
            if through < from {
                return Err("invalid_arguments");
            }
            Ok(Some((from, through)))
        }
        _ => Err("invalid_arguments"),
    }
}

fn failed(error: ArchiveLoadError) -> &'static str {
    match error {
        ArchiveLoadError::Store(error) => error.code(),
        ArchiveLoadError::ObjectMissing(_) | ArchiveLoadError::InventoryMismatch => {
            "ledger_archive_incomplete"
        }
        ArchiveLoadError::DoneUnreadable(_) | ArchiveLoadError::ObjectUnreadable(_) => {
            "ledger_archive_unreadable"
        }
        ArchiveLoadError::DigestMismatch(_) => "ledger_archive_digest_mismatch",
        ArchiveLoadError::TotalsOverflow => "ledger_archive_totals_overflow",
        ArchiveLoadError::Load { .. } => "ledger_archive_plan_failed",
    }
}

pub(super) fn command(flags: &BTreeMap<&str, &str>) -> Result<(), &'static str> {
    let range = interval(flags)?;
    let at = flags.get("at").map(|text| time(text)).transpose()?;
    let (settings, _, env) = settings::load_backup_buckets()?;
    let now = Utc::now();
    let line = failover::block_on(async move {
        let evidence = S3Bucket::evidence(&settings, env)?;
        let mut points = Vec::new();
        for store in [Store::Pg, Store::Ch, Store::Ledger] {
            points.extend(read_points(&evidence, store).await?);
        }
        let plan = choose(&points, at.unwrap_or(now), now);
        let Some((from, through)) = range else {
            return serde_json::to_string(&plan).map_err(|_| "output_failed");
        };
        // Same operator evidence bucket and credentials. Do not request
        // access to the worker or the control-plane writer.
        let archive = S3LedgerArchive::from_config(
            &LedgerArchiveSettings {
                endpoint: settings.endpoint,
                bucket: settings.bucket,
                region: settings.region,
                path_style: settings.path_style,
                access_key_id: settings.access_key_id,
                secret_access_key: settings.secret_access_key,
                ..Default::default()
            },
            env,
        )?;
        let summary = preview_archive(&archive, from, through)
            .await
            .map_err(failed)?;
        let mut result = serde_json::to_value(plan).map_err(|_| "output_failed")?;
        result["ledger_archive"] = serde_json::to_value(summary).map_err(|_| "output_failed")?;
        serde_json::to_string(&result).map_err(|_| "output_failed")
    })?;
    output(&format!("{line}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restore::{command, flags};

    #[test]
    fn planning_only_accepts_complete_utc_ranges() {
        assert_eq!(interval(&flags(&[]).expect("empty")), Ok(None));
        let pair = [
            "--ledger-through",
            "2024-02-29",
            "--at",
            "2024-02-28T12:00:00Z",
            "--ledger-from",
            "2024-02-29",
        ];
        let leap = day("2024-02-29").expect("date");
        assert_eq!(
            interval(&flags(&pair).expect("pair")),
            Ok(Some((leap, leap)))
        );
    }

    #[test]
    fn bad_plans_stop_before_opening_buckets() {
        for args in [
            &["plan", "--ledger-through", "2024-01-03"][..],
            &["plan", "--ledger-from", "2024-01-03"],
            &[
                "plan",
                "--ledger-from",
                "2024-01-03",
                "--ledger-through",
                "2024-01-02",
            ],
            &[
                "plan",
                "--ledger-from",
                "2024-2-2",
                "--ledger-through",
                "2024-02-29",
            ],
            &[
                "plan",
                "--ledger-from",
                "2023-02-29",
                "--ledger-through",
                "2024-02-29",
            ],
            &[
                "plan",
                "--ledger-from",
                "2023-01-01",
                "--ledger-through",
                "9999-12-31",
            ],
            &[
                "plan",
                "--ledger-from",
                "2024-01-03",
                "--ledger-from",
                "2024-01-02",
            ],
            &["plan", "--at", "yesterday"],
            &["plan", "--load", "true"],
        ] {
            assert_eq!(command(args), Err("invalid_arguments"), "{args:?}");
        }
    }
}

//! The inclusive UTC bounds come from the control-plane evidence. Never
//! infer them from the subset of objects still visible in the bucket.
use super::{Outcome, failed, unavailable};
use crate::restore::cp_restore::ledger::archive_record::Manifest;
use chrono::NaiveDate;
use metrilark_metering::archive::StoreError;
use metrilark_storage::ledger_archive::S3LedgerArchive;
use serde_json::json;
use std::collections::BTreeMap;
use std::future::Future;

/// Build the snapshot's independent inventory without downloading any
/// usage objects. The live reader verifies those bodies against the pins.
pub async fn archive_digests(
    store: &S3LedgerArchive,
    from: NaiveDate,
    through: NaiveDate,
) -> Result<BTreeMap<NaiveDate, [u8; 32]>, Outcome> {
    Ok(read(store, from, through)
        .await?
        .into_iter()
        .map(|(day, manifest)| (day, manifest.sha256))
        .collect())
}

/// Read the fixed daily keys only after the selected backup has supplied
/// both edges. Each first completion record must be the one in that copy.
pub(super) async fn pinned(
    store: &S3LedgerArchive,
    copy: &crate::backup::ledger::LedgerCopy,
) -> Result<BTreeMap<NaiveDate, [u8; 32]>, Outcome> {
    let mut result = BTreeMap::new();
    for (&day, expected) in copy.days() {
        let bytes = store
            .first_done(day)
            .await
            .map_err(|e| unavailable(e.code()))?;
        let manifest = Manifest::parse(day, &bytes)?;
        if expected.done
            != (
                bytes.len() as u64,
                crate::restore::cp_restore::ledger::sha256(&bytes),
            )
            || expected.object != (manifest.bytes as u64, manifest.sha256)
            || manifest.done_at > copy.pin().point.finished_at
            || manifest.done_at.date_naive() <= day
        {
            return Err(failed("ledger_archive_copy_mismatch", json!({"day":day})));
        }
        result.insert(day, manifest.sha256);
    }
    Ok(result)
}

pub(super) async fn read(
    store: &S3LedgerArchive,
    from: NaiveDate,
    through: NaiveDate,
) -> Result<BTreeMap<NaiveDate, Manifest>, Outcome> {
    inventory(from, through, |day| store.first_done(day)).await
}

async fn inventory<F: Future<Output = Result<Vec<u8>, StoreError>>>(
    from: NaiveDate,
    through: NaiveDate,
    mut first_done: impl FnMut(NaiveDate) -> F,
) -> Result<BTreeMap<NaiveDate, Manifest>, Outcome> {
    let bad = || unavailable("ledger_archive_incomplete");
    if through < from {
        return Err(bad());
    }
    let mut records = BTreeMap::new();
    let mut day = from;
    loop {
        let bytes = first_done(day)
            .await
            .map_err(|error| unavailable(error.code()))?;
        records.insert(day, Manifest::parse(day, &bytes)?);
        if day == through {
            return Ok(records);
        }
        day = day.succ_opt().ok_or_else(bad)?;
    }
}

impl Manifest {
    fn parse(day: NaiveDate, bytes: &[u8]) -> Result<Self, Outcome> {
        Self::decode(day, bytes).ok_or_else(|| unavailable("ledger_archive_unreadable"))
    }

    /// The latest record must still describe the first version's object.
    /// verify_day then checks its bytes, SHA-256 and row counts in one read.
    pub(super) fn check(
        &self,
        day: NaiveDate,
        pin: Option<&[u8; 32]>,
        current: &[u8],
    ) -> Result<(), Outcome> {
        let pin = pin.ok_or_else(|| unavailable("ledger_archive_incomplete"))?;
        let latest = Self::parse(day, current)?;
        if *pin != self.sha256 || latest.sha256 != self.sha256 {
            return Err(failed("ledger_archive_digest_mismatch", json!({"day":day})));
        }
        if &latest != self {
            return Err(unavailable("ledger_archive_manifest_changed"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restore::cp_restore::ledger::hex;
    use metrilark_metering::archive::{ARCHIVE_FORMAT, object_key};
    use serde_json::Value;
    use std::future::ready;

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, day).expect("day")
    }

    fn record(day: NaiveDate) -> Value {
        json!({
            "format": ARCHIVE_FORMAT,
            "day": day, "object": object_key(day),
            "sha256": hex(&[1; 32]), "bytes": 200,
            "usage_rows": 1, "adjustment_rows": 0,
            "done_at": "2026-12-05T05:00:00Z",
        })
    }

    #[tokio::test]
    async fn inclusive_inventory_needs_every_day_even_at_the_edges() {
        let all = inventory(date(1), date(3), |day| {
            ready(Ok(record(day).to_string().into_bytes()))
        })
        .await
        .expect("inventory");
        assert_eq!(
            all.keys().copied().collect::<Vec<_>>(),
            [date(1), date(2), date(3)]
        );
        for missing in [date(1), date(2), date(3)] {
            let result = inventory(date(1), date(3), |day| {
                ready(if day == missing {
                    Err(StoreError::Rejected)
                } else {
                    Ok(record(day).to_string().into_bytes())
                })
            })
            .await;
            assert!(matches!(result, Err(Outcome::Unavailable { .. })));
        }
        let reversed = inventory(date(3), date(2), |_| ready(Ok(Vec::new()))).await;
        assert_eq!(reversed, Err(unavailable("ledger_archive_incomplete")));
    }

    #[test]
    fn rejects_wrong_day_key_version_hash_duplicate_or_invalid_fields() {
        let day = date(1);
        for (field, invalid) in [
            ("day", json!(date(2))),
            ("object", json!(object_key(date(2)))),
            ("format", json!("other")),
            ("sha256", json!("+1".repeat(32))),
            ("sha256", json!("ff")),
            ("bytes", json!(0)),
            ("usage_rows", json!(-1)),
            ("done_at", Value::Null),
        ] {
            let mut malformed = record(day);
            malformed[field] = invalid;
            assert!(
                Manifest::parse(day, malformed.to_string().as_bytes()).is_err(),
                "{field}"
            );
        }
        let tuple = json!([
            ARCHIVE_FORMAT,
            day,
            object_key(day),
            hex(&[1; 32]),
            200,
            1,
            0,
            "2026-12-05T05:00:00Z"
        ]);
        assert!(Manifest::parse(day, tuple.to_string().as_bytes()).is_err());
        let duplicate = record(day)
            .to_string()
            .replacen('{', r#"{"usage_rows":0,"#, 1);
        assert!(Manifest::parse(day, duplicate.as_bytes()).is_err());
    }

    #[test]
    fn a_replacement_manifest_cannot_validate_itself_with_a_matching_snapshot_pin() {
        let day = date(1);
        let mut current = record(day);
        let first = Manifest::parse(day, current.to_string().as_bytes()).expect("first");
        let check = |pin, value: &Value| first.check(day, pin, value.to_string().as_bytes());
        assert_eq!(check(Some(&[1; 32]), &current), Ok(()));
        assert!(check(None, &current).is_err());
        assert!(check(Some(&[2; 32]), &current).is_err());
        current["usage_rows"] = json!(2);
        assert!(check(Some(&[1; 32]), &current).is_err());
        current["sha256"] = json!(hex(&[2; 32]));
        assert!(matches!(
            check(Some(&[2; 32]), &current),
            Err(Outcome::Failed { .. })
        ));
    }
}

//! Check 1: the objects of each chosen copy hash to what the FIRST version of
//! its `.done.json` recorded. A later version of a manifest can only be a
//! substitution, so it never counts; each object is read by the version the
//! manifest names. Every read goes by version, except the explicit
//! single-version stand (`VerifyHistory::SingleVersionStand`: development,
//! test or staging-local, an http loopback endpoint, and
//! `METRILARK__RESTORE_VERIFY__SINGLE_VERSION_STAND=true`), whose Garage keeps
//! one version per key. A pass says which: `"history"` is `"versioned"` or
//! `"single_version_stand"`.
//!
//! A consistent restore uses a copy of every store: a store not named makes
//! the check unavailable, never a pass over the others.
use super::Outcome;
use crate::backup::manifest::{ObjectEntry, Store, done_key, sha256_hex};
use metrilark_storage::backup_store::{BucketError, ManifestHistory, VersionedSource};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// One manifest entry and what the bucket holds for it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectRead {
    pub entry: ObjectEntry,
    /// `(size, sha256 hex)` read now; `None` when the version is gone.
    pub actual: Option<(u64, String)>,
}

impl ObjectRead {
    fn matches(&self) -> bool {
        self.actual.as_ref().is_some_and(|(size, sha256)| {
            *size == self.entry.size && sha256.eq_ignore_ascii_case(&self.entry.sha256)
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyRead {
    ManifestMissing,
    /// Does not parse, or names another store or id.
    ManifestInvalid,
    Objects(Vec<ObjectRead>),
}

/// One copy the operator named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyEvidence {
    pub store: Store,
    pub backup_id: String,
    pub read: CopyRead,
}

const STORES: [Store; 3] = [Store::Pg, Store::Ch, Store::Ledger];

/// `Some` (unavailable) unless every store's copy is named: verify cannot
/// vouch for a copy nobody named.
pub fn copies_not_given(given: &[Store]) -> Option<Outcome> {
    let missing: Vec<&str> = STORES
        .iter()
        .filter(|store| !given.contains(store))
        .map(|store| store.as_str())
        .collect();
    (!missing.is_empty()).then(|| Outcome::Missing {
        code: "copies_not_given",
        details: json!({"missing": missing}),
    })
}

pub fn copy_sha256(copies: &[CopyEvidence]) -> Outcome {
    let given: Vec<Store> = copies.iter().map(|copy| copy.store).collect();
    if let Some(missing) = copies_not_given(&given) {
        return missing;
    }
    let mut problems = Vec::new();
    let mut first_code = None;
    for copy in copies {
        if let Some((code, keys)) = problem(&copy.read) {
            first_code.get_or_insert(code);
            problems.push(json!({
                "store": copy.store.as_str(),
                "backup_id": copy.backup_id,
                "problem": code,
                "keys": keys,
            }));
        }
    }
    match first_code {
        Some(code) => Outcome::Failed {
            code,
            details: json!({"copies": problems}),
        },
        None => Outcome::Passed(json!({"copies": summary(copies)})),
    }
}

/// The first problem of one copy and the keys it concerns.
fn problem(read: &CopyRead) -> Option<(&'static str, Vec<String>)> {
    let objects = match read {
        CopyRead::ManifestMissing => return Some(("done_manifest_missing", Vec::new())),
        CopyRead::ManifestInvalid => return Some(("done_manifest_invalid", Vec::new())),
        CopyRead::Objects(objects) if objects.is_empty() => {
            return Some(("copy_objects_empty", Vec::new()));
        }
        CopyRead::Objects(objects) => objects,
    };
    let keys = |gone: bool| -> Vec<String> {
        objects
            .iter()
            .filter(|object| !object.matches() && object.actual.is_none() == gone)
            .map(|object| object.entry.key.clone())
            .collect()
    };
    let (mismatched, missing) = (keys(false), keys(true));
    if !mismatched.is_empty() {
        Some(("copy_sha256_mismatch", mismatched))
    } else if !missing.is_empty() {
        Some(("copy_object_missing", missing))
    } else {
        None
    }
}

fn summary(copies: &[CopyEvidence]) -> Vec<Value> {
    copies
        .iter()
        .map(|copy| {
            let objects = match &copy.read {
                CopyRead::Objects(objects) => objects.len(),
                _ => 0,
            };
            json!({"store": copy.store.as_str(), "backup_id": copy.backup_id, "objects": objects})
        })
        .collect()
}

/// The fields check 1 needs; the rest of the manifest is `restore plan`'s.
#[derive(Deserialize)]
struct DoneObjects {
    backup_id: String,
    store: Store,
    objects: Vec<ObjectEntry>,
}

/// The ClickHouse manifest from both replay phases, plus the selected
/// ledger manifest when the restore used a registered hourly archive.
#[derive(Debug, PartialEq, Eq)]
pub struct ReplayCopy {
    pub(crate) backup_id: String,
    pub(crate) manifest_sha256: String,
    pub(crate) ledger: Option<crate::backup::ledger::LedgerPin>,
}

impl ReplayCopy {
    /// A positive check must identify exactly one replayed ClickHouse copy.
    pub(crate) fn supports(&self, report: &Value) -> bool {
        let Some(checks) = report["checks"].as_array() else {
            return false;
        };
        let mut copies = checks.iter().filter(|c| c["check"] == "copy_sha256");
        let Some(check) = copies.next() else {
            return report["verified"] == false;
        };
        if copies.next().is_some() {
            return false;
        }
        if check["outcome"] != "passed" {
            return report["verified"] == false;
        }
        let details = &check["details"];
        let Some(rows) = details["copies"].as_array() else {
            return false;
        };
        let exactly_one = |store: Store, id: &str| {
            let mut matching = rows.iter().filter(|row| row["store"] == store.as_str());
            matching.next().is_some_and(|row| {
                row["backup_id"] == id && row["objects"].as_u64().is_some_and(|n| n > 0)
            }) && matching.next().is_none()
        };
        details["step12_manifest_sha256"] == self.manifest_sha256
            && exactly_one(Store::Ch, &self.backup_id)
            && self.ledger.as_ref().is_none_or(|pin| {
                details["step9_manifest_sha256"] == sha256_hex(&pin.manifest_sha256)
                    && exactly_one(Store::Ledger, &pin.point.backup_id)
            })
    }

    fn matches(&self, store: Store, id: &str, body: &[u8]) -> bool {
        match store {
            Store::Ch => {
                self.backup_id == id
                    && self
                        .manifest_sha256
                        .eq_ignore_ascii_case(&sha256_hex(&Sha256::digest(body).into()))
            }
            Store::Ledger => self.ledger.as_ref().is_none_or(|pin| {
                pin.point.backup_id == id
                    && pin.manifest_sha256 == <[u8; 32]>::from(Sha256::digest(body))
            }),
            Store::Pg => true,
        }
    }
}

/// Reads one copy: the first version of its done manifest, then every object
/// it lists by the recorded version.
pub async fn read_copy(
    evidence: &dyn ManifestHistory,
    source: &dyn VersionedSource,
    store: Store,
    backup_id: &str,
) -> Result<CopyEvidence, BucketError> {
    read_bound(evidence, source, store, backup_id, None).await
}

async fn read_bound(
    evidence: &dyn ManifestHistory,
    source: &dyn VersionedSource,
    store: Store,
    backup_id: &str,
    replay: Option<&ReplayCopy>,
) -> Result<CopyEvidence, BucketError> {
    let read = match evidence.first_version(&done_key(store, backup_id)).await? {
        None => CopyRead::ManifestMissing,
        Some(body) if replay.is_some_and(|p| !p.matches(store, backup_id, &body)) => {
            CopyRead::ManifestInvalid
        }
        Some(body) => match serde_json::from_slice::<DoneObjects>(&body) {
            Ok(done) if done.store == store && done.backup_id == backup_id => {
                CopyRead::Objects(rehash(source, done.objects).await?)
            }
            _ => CopyRead::ManifestInvalid,
        },
    };
    Ok(CopyEvidence {
        store,
        backup_id: backup_id.to_owned(),
        read,
    })
}

async fn rehash(
    source: &dyn VersionedSource,
    entries: Vec<ObjectEntry>,
) -> Result<Vec<ObjectRead>, BucketError> {
    let mut objects = Vec::with_capacity(entries.len());
    for entry in entries {
        let digest = source
            .digest_version(&entry.key, entry.version_id.as_deref())
            .await?;
        let actual = digest.map(|digest| (digest.size, sha256_hex(&digest.sha256)));
        objects.push(ObjectRead { entry, actual });
    }
    Ok(objects)
}

/// Check 1 end to end; a bucket that cannot be read makes it unavailable.
pub async fn run_copy_sha256(
    evidence: &dyn ManifestHistory,
    source: &dyn VersionedSource,
    copies: &[(Store, String)],
) -> Outcome {
    run_copy_sha256_by_store(evidence, |_| source, copies).await
}

/// The operator pins the source per store. A manifest can select neither
/// another bucket nor a different credential by changing its object keys.
pub async fn run_copy_sha256_by_store<'a>(
    evidence: &dyn ManifestHistory,
    source: impl Fn(Store) -> &'a dyn VersionedSource,
    copies: &[(Store, String)],
) -> Outcome {
    run_copy_sha256_pinned(evidence, source, copies, None).await
}

/// Validate the same manifest bytes that selected the replay checkpoint.
/// Check the pin on the read used to select objects, never on a second GET.
pub async fn run_copy_sha256_pinned<'a>(
    evidence: &dyn ManifestHistory,
    source: impl Fn(Store) -> &'a dyn VersionedSource,
    copies: &[(Store, String)],
    replay: Option<&ReplayCopy>,
) -> Outcome {
    let given: Vec<Store> = copies.iter().map(|(store, _)| *store).collect();
    if let Some(missing) = copies_not_given(&given) {
        return missing;
    }
    let single_version = evidence.reads_single_version()
        || copies
            .iter()
            .any(|(store, _)| source(*store).reads_single_version());
    let mut read = Vec::with_capacity(copies.len());
    for (store, backup_id) in copies {
        match read_bound(evidence, source(*store), *store, backup_id, replay).await {
            Ok(copy) => read.push(copy),
            Err(error) => return Outcome::Unavailable { code: error.code() },
        }
    }
    let mut result = copy_sha256(&read);
    if let Outcome::Passed(details) = &mut result {
        details["history"] = json!(if single_version {
            "single_version_stand"
        } else {
            "versioned"
        });
        if let Some(pin) = replay {
            details["step12_manifest_sha256"] = json!(pin.manifest_sha256);
            if let Some(ledger) = &pin.ledger {
                details["step9_manifest_sha256"] = json!(sha256_hex(&ledger.manifest_sha256));
            }
        }
    }
    result
}

//! `restore verify` over pure evidence: one violation per check.
use super::*;
use crate::backup::manifest::{ObjectEntry, Store, done_key};
use crate::restore::cp_failover::SaltStep;
use crate::restore::cp_restore::StoredDigest;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_processing::builder::{AggDaySnapshot, DayTotals, ProjectDay, VerifyOutcome};
use metrilark_storage::backup_store::{
    BucketFuture, ManifestHistory, ObjectDigest, VersionedSource,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;

const SHA_A: &str = "aa11";
const SHA_B: &str = "bb22";

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("time")
        .with_timezone(&Utc)
}

fn object(key: &str, sha256: &str, actual: Option<&str>) -> ObjectRead {
    ObjectRead {
        entry: ObjectEntry {
            key: key.to_owned(),
            version_id: Some("v1".to_owned()),
            size: 10,
            sha256: sha256.to_owned(),
        },
        actual: actual.map(|sha256| (10, sha256.to_owned())),
    }
}

/// The three copies a restore names: `pg` reads as given, the other two
/// match their manifests.
fn copies(pg: CopyRead) -> Vec<CopyEvidence> {
    let clean = || CopyRead::Objects(vec![object("base/1", SHA_A, Some(SHA_A))]);
    [
        (Store::Pg, pg),
        (Store::Ch, clean()),
        (Store::Ledger, clean()),
    ]
    .into_iter()
    .map(|(store, read)| CopyEvidence {
        store,
        backup_id: format!("{}-1", store.as_str()),
        read,
    })
    .collect()
}

fn step(passed: bool) -> Option<SaltStep> {
    Some(SaltStep {
        at: at("2026-12-17T01:00:00Z"),
        passed,
    })
}

fn epoch_evidence(ledger: Option<i32>) -> EpochEvidence {
    EpochEvidence {
        journal_meta: 3,
        journal_cursor: 3,
        journal_ledger_position: Some(3),
        ledger_cursor: ledger,
        clickhouse: Some(3),
    }
}

pub(super) const PROJECT: Uuid = Uuid::from_u128(0x11);
const ENVIRONMENT: Uuid = Uuid::from_u128(0x22);

pub(super) fn project_day() -> ProjectDay {
    ProjectDay {
        project_id: PROJECT,
        environment_id: ENVIRONMENT,
        analytic_date: NaiveDate::from_ymd_opt(2026, 12, 1).expect("date"),
    }
}

/// One deleted project counted in ClickHouse with `rows` left.
pub(super) fn registry_evidence(rows: u64) -> RegistryRowsEvidence {
    RegistryRowsEvidence {
        counts: vec![EntryCount {
            target: RegistryTarget::Project(PROJECT),
            store: RowStore::ClickHouse,
            rows,
        }],
        skipped: Vec::new(),
    }
}

pub(super) fn snapshot(visitors: u64) -> AggDaySnapshot {
    let day = project_day();
    AggDaySnapshot {
        project_id: day.project_id,
        environment_id: day.environment_id,
        analytic_date: day.analytic_date,
        metrics_v: 1,
        visitors,
        visits: 4,
        pageviews: 9,
        events: 12,
        server_events: 0,
    }
}

pub(super) fn agg_evidence(outcome: VerifyOutcome) -> AggDayEvidence {
    AggDayEvidence {
        seed: "2026-12-17T00:00:00Z".to_owned(),
        days: vec![DayVerdict {
            day: project_day(),
            outcome,
        }],
    }
}

/// A stored digest against ClickHouse's current dimension hash.
pub(super) fn digest_evidence(dim_hash: [u8; 32]) -> FrozenDigestEvidence {
    let day = project_day();
    let totals = DayTotals {
        visitors: 3,
        visits: 4,
        pageviews: 9,
        events: 12,
    };
    let stored = StoredDigest {
        project_id: day.project_id,
        environment_id: day.environment_id,
        analytic_date: day.analytic_date,
        metrics_v: 1,
        visitors: totals.visitors,
        visits: totals.visits,
        pageviews: totals.pageviews,
        events: totals.events,
        dim_hash: vec![7; 32],
    };
    FrozenDigestEvidence {
        seed: "2026-12-17T00:00:00Z".to_owned(),
        days: vec![DigestCheck {
            stored,
            recomputed: Some(RecomputedDigest { totals, dim_hash }),
            dim_hash_skip: None,
        }],
        skips: FrozenSkips::default(),
    }
}

/// Every check passing. Checks 7 and 10 have no reader yet: a stand-in
/// pass shows the verdict would follow them once they do.
fn passing(check: Check) -> Outcome {
    match check {
        Check::CopySha256 => copy_sha256(&copies(CopyRead::Objects(vec![
            object("base/1", SHA_A, Some(SHA_A)),
            object("base/2", SHA_B, Some("BB22")),
        ]))),
        Check::Salt => salt(&SaltEvidence {
            step: step(true),
            check_passed: true,
        }),
        Check::ExportKeys => export_keys(&ExportKeysEvidence {
            shredded: 2,
            remaining: 0,
        }),
        Check::RegistrySeq => registry_seq(&RegistrySeqEvidence {
            control_plane: Some(12),
            copy: Some(12),
        }),
        Check::Epochs => epochs(&epoch_evidence(Some(3))),
        Check::RegistryRows => registry_rows(&registry_evidence(0)),
        Check::AggDay => agg_day(&agg_evidence(VerifyOutcome::Match)),
        Check::FrozenDayDigest => frozen_day_digest(&digest_evidence([7; 32])),
        Check::Canary => canary::compare(
            1,
            2,
            &[canary::Hour {
                hour_index: 1,
                total: 60,
                minutes_seen: 60,
                matching: 60,
            }],
        ),
        Check::Ledger => Outcome::Passed(serde_json::json!({"stand_in": true})),
    }
}

/// Each check's own violation; for checks 7 and 10, without a reader, it is
/// the unavailable outcome they return today.
fn violation(check: Check) -> (Outcome, &'static str) {
    let outcome = match check {
        Check::CopySha256 => copy_sha256(&copies(CopyRead::Objects(vec![
            object("base/1", SHA_A, Some(SHA_A)),
            object("base/2", SHA_B, Some(SHA_A)),
        ]))),
        Check::Salt => salt(&SaltEvidence {
            step: None,
            check_passed: false,
        }),
        Check::ExportKeys => export_keys(&ExportKeysEvidence {
            shredded: 2,
            remaining: 1,
        }),
        Check::RegistryRows => registry_rows(&registry_evidence(3)),
        Check::RegistrySeq => registry_seq(&RegistrySeqEvidence {
            control_plane: Some(11),
            copy: Some(12),
        }),
        Check::Epochs => epochs(&epoch_evidence(Some(4))),
        Check::Ledger => pending::ledger(),
        Check::AggDay => agg_day(&agg_evidence(VerifyOutcome::Mismatch {
            stored: snapshot(3),
            recomputed: snapshot(2),
        })),
        Check::FrozenDayDigest => frozen_day_digest(&digest_evidence([8; 32])),
        Check::Canary => canary::compare(1, 2, &[]),
    };
    let code = match check {
        Check::CopySha256 => "copy_sha256_mismatch",
        Check::Salt => "salt_step_missing",
        Check::ExportKeys => "export_keys_remaining",
        Check::RegistryRows => "registry_rows_remain",
        Check::RegistrySeq => "registry_seq_behind_copy",
        Check::Epochs => "epochs_disagree",
        Check::Ledger => "ledger_hourly_evidence_unavailable",
        Check::AggDay => "agg_day_mismatch",
        Check::FrozenDayDigest => "frozen_digest_mismatch",
        Check::Canary => "canary_mismatch",
    };
    (outcome, code)
}

pub(super) fn code(outcome: &Outcome) -> Option<&'static str> {
    match outcome {
        Outcome::Passed(_) => None,
        Outcome::Failed { code, .. }
        | Outcome::Unavailable { code }
        | Outcome::Missing { code, .. } => Some(code),
    }
}

#[test]
fn restore_verify_ten_checks() {
    let all_pass = Report::new(Check::ALL.map(|check| (check, passing(check))).to_vec());
    assert!(all_pass.verified());
    assert_eq!(all_pass.to_json()["verified"], true);
    for broken in Check::ALL {
        let (bad, expected) = violation(broken);
        let outcomes = Check::ALL
            .map(|check| {
                let outcome = if check == broken {
                    bad.clone()
                } else {
                    passing(check)
                };
                (check, outcome)
            })
            .to_vec();
        let report = Report::new(outcomes);
        assert!(!report.verified(), "{broken:?}");
        let not_passed: Vec<_> = report
            .checks
            .iter()
            .filter(|(_, outcome)| !outcome.passed())
            .map(|(check, outcome)| (*check, code(outcome)))
            .collect();
        assert_eq!(not_passed, [(broken, Some(expected))]);
        let json = report.to_json();
        assert_eq!(json["verified"], false);
        let entry = &json["checks"][Check::ALL
            .iter()
            .position(|check| *check == broken)
            .expect("listed")];
        assert_eq!(entry["check"], broken.as_str());
        assert_eq!(entry["code"], expected);
    }
}

#[test]
fn restore_verify_a_check_nobody_ran_is_unavailable() {
    let outcomes = Check::ALL
        .iter()
        .filter(|check| **check != Check::Canary)
        .map(|check| (*check, passing(*check)))
        .collect();
    let report = Report::new(outcomes);
    assert!(!report.verified());
    assert_eq!(report.checks.len(), 10);
    assert_eq!(
        report.checks[9],
        (
            Check::Canary,
            Outcome::Unavailable {
                code: "check_not_run"
            }
        )
    );
    assert_eq!(
        report.to_json()["checks"][9],
        serde_json::json!({"check": "canary", "outcome": "unavailable", "code": "check_not_run"})
    );
}

#[test]
fn restore_verify_copy_problems_each_fail() {
    assert_eq!(
        code(&copy_sha256(&[])),
        Some("copies_not_given"),
        "no copy named"
    );
    let two = &copies(CopyRead::ManifestMissing)[1..];
    let Outcome::Missing { details, .. } = copy_sha256(two) else {
        panic!("a store not named is unavailable");
    };
    assert_eq!(details["missing"], serde_json::json!(["pg"]));
    for (read, expected) in [
        (CopyRead::ManifestMissing, "done_manifest_missing"),
        (CopyRead::ManifestInvalid, "done_manifest_invalid"),
        (CopyRead::Objects(Vec::new()), "copy_objects_empty"),
        (
            CopyRead::Objects(vec![object("base/1", SHA_A, None)]),
            "copy_object_missing",
        ),
    ] {
        assert_eq!(code(&copy_sha256(&copies(read))), Some(expected));
    }
    let mut resized = object("base/1", SHA_A, Some(SHA_A));
    resized.actual = Some((11, SHA_A.to_owned()));
    assert_eq!(
        code(&copy_sha256(&copies(CopyRead::Objects(vec![resized])))),
        Some("copy_sha256_mismatch")
    );
}

#[test]
fn restore_verify_salt_needs_a_passed_step_and_a_passed_check() {
    let failed_step = SaltEvidence {
        step: step(false),
        check_passed: false,
    };
    assert_eq!(code(&salt(&failed_step)), Some("salt_step_failed"));
    let old_salt = SaltEvidence {
        step: step(true),
        check_passed: false,
    };
    assert_eq!(code(&salt(&old_salt)), Some("salt_check_failed"));
}

#[test]
fn restore_verify_epochs_need_the_ledger_cursor_and_the_checkpoint() {
    assert_eq!(
        code(&epochs(&epoch_evidence(None))),
        Some("ledger_cursor_missing")
    );
    let no_mirror = EpochEvidence {
        journal_ledger_position: None,
        ..epoch_evidence(Some(3))
    };
    assert!(epochs(&no_mirror).passed());
    let stale_mirror = EpochEvidence {
        journal_ledger_position: Some(2),
        ..epoch_evidence(Some(3))
    };
    assert_eq!(code(&epochs(&stale_mirror)), Some("epochs_disagree"));
    let no_checkpoint = EpochEvidence {
        clickhouse: None,
        ..epoch_evidence(Some(3))
    };
    assert_eq!(
        code(&epochs(&no_checkpoint)),
        Some("clickhouse_checkpoint_missing")
    );
    let old_checkpoint = EpochEvidence {
        clickhouse: Some(2),
        ..epoch_evidence(Some(3))
    };
    assert_eq!(code(&epochs(&old_checkpoint)), Some("epochs_disagree"));
    assert!(
        registry_seq(&RegistrySeqEvidence {
            control_plane: None,
            copy: None
        })
        .passed()
    );
}

/// The evidence bucket as its first versions; the source by (key, version).
#[derive(Default)]
struct Buckets {
    manifests: BTreeMap<String, Vec<u8>>,
    objects: BTreeMap<(String, Option<String>), Vec<u8>>,
}

impl ManifestHistory for Buckets {
    fn first_version<'a>(&'a self, key: &'a str) -> BucketFuture<'a, Option<Vec<u8>>> {
        let found = self.manifests.get(key).cloned();
        Box::pin(async move { Ok(found) })
    }
}

impl VersionedSource for Buckets {
    fn digest_version<'a>(
        &'a self,
        key: &'a str,
        version_id: Option<&'a str>,
    ) -> BucketFuture<'a, Option<ObjectDigest>> {
        let found = self
            .objects
            .get(&(key.to_owned(), version_id.map(str::to_owned)))
            .map(|body| ObjectDigest {
                key: key.to_owned(),
                version_id: version_id.map(str::to_owned),
                size: body.len() as u64,
                sha256: Sha256::digest(body).into(),
            });
        Box::pin(async move { Ok(found) })
    }
}

fn manifest(store: &str, id: &str, body: &[u8], version: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "backup_id": id,
        "store": store,
        "finished_at": "2026-12-16T00:00:00Z",
        "objects": [{
            "key": "base/1",
            "version_id": version,
            "size": body.len(),
            "sha256": crate::backup::manifest::sha256_hex(&Sha256::digest(body).into()),
        }],
    }))
    .expect("manifest")
}

#[tokio::test]
async fn restore_verify_rehashes_the_recorded_version() {
    let mut buckets = Buckets::default();
    for store in [Store::Pg, Store::Ch, Store::Ledger] {
        let id = format!("{}-1", store.as_str());
        buckets.manifests.insert(
            done_key(store, &id),
            manifest(store.as_str(), &id, b"first", "v1"),
        );
    }
    buckets
        .objects
        .insert(("base/1".into(), Some("v1".into())), b"first".to_vec());
    // A newer version under the same key is not what the manifest vouched for.
    buckets
        .objects
        .insert(("base/1".into(), Some("v2".into())), b"later".to_vec());
    let copies = [
        (Store::Pg, "pg-1".to_owned()),
        (Store::Ch, "ch-1".to_owned()),
        (Store::Ledger, "ledger-1".to_owned()),
    ];
    assert!(run_copy_sha256(&buckets, &buckets, &copies).await.passed());

    buckets
        .objects
        .insert(("base/1".into(), Some("v1".into())), b"swapped".to_vec());
    let outcome = run_copy_sha256(&buckets, &buckets, &copies).await;
    assert_eq!(code(&outcome), Some("copy_sha256_mismatch"));

    let other_id = [
        (Store::Pg, "pg-2".to_owned()),
        (Store::Ch, "ch-1".to_owned()),
        (Store::Ledger, "ledger-1".to_owned()),
    ];
    buckets.manifests.insert(
        done_key(Store::Pg, "pg-2"),
        manifest("pg", "pg-1", b"first", "v1"),
    );
    let outcome = run_copy_sha256(&buckets, &buckets, &other_id).await;
    assert_eq!(code(&outcome), Some("done_manifest_invalid"));
}

#[tokio::test]
async fn each_copy_uses_its_own_bucket_even_for_identical_keys_and_versions() {
    let mut evidence = Buckets::default();
    let mut sources = [Buckets::default(), Buckets::default(), Buckets::default()];
    let copies =
        [Store::Ledger, Store::Pg, Store::Ch].map(|store| (store, format!("{}-1", store.as_str())));
    for ((store, id), source) in copies.iter().zip(&mut sources) {
        let bytes = store.as_str().as_bytes();
        evidence.manifests.insert(
            done_key(*store, id),
            manifest(store.as_str(), id, bytes, "v1"),
        );
        source
            .objects
            .insert(("base/1".into(), Some("v1".into())), bytes.to_vec());
    }
    let routed = run_copy_sha256_by_store(
        &evidence,
        |store| match store {
            Store::Ledger => &sources[0],
            Store::Pg => &sources[1],
            Store::Ch => &sources[2],
        },
        &copies,
    )
    .await;
    assert!(routed.passed());
    let wrong = run_copy_sha256(&evidence, &sources[0], &copies).await;
    assert_eq!(code(&wrong), Some("copy_sha256_mismatch"));
}

#[test]
fn positive_copy_report_must_identify_the_registered_archive_once() {
    use crate::backup::{ledger::LedgerPin, plan::PlanPoint};
    use serde_json::json;
    let now = at("2026-12-16T00:00:00Z");
    let day = (now - chrono::Duration::days(1)).date_naive();
    let pin = ReplayCopy {
        backup_id: "ch-1".into(),
        manifest_sha256: "ab".repeat(32),
        ledger: Some(LedgerPin {
            at: now,
            point: PlanPoint {
                backup_id: "ledger-1".into(),
                store: Store::Ledger,
                started_at: now,
                finished_at: now,
                expires_at: now + Store::Ledger.lifetime(),
            },
            manifest_sha256: [0x42; 32],
            from: day,
            through: day,
        }),
    };
    let copies = [Store::Pg, Store::Ch, Store::Ledger].map(|s| {
        json!({
            "store":s.as_str(),"backup_id":format!("{}-1",s.as_str()),"objects":2,
        })
    });
    let report = json!({"verified":false,"checks":[
        {"check":"ledger","outcome":"unavailable"},
        {"check":"copy_sha256","outcome":"passed","details":{
            "copies":copies,"step9_manifest_sha256":"42".repeat(32),"step12_manifest_sha256":"ab".repeat(32)
        }}
    ]});
    assert!(pin.supports(&report));
    for (field, value) in [
        ("step9_manifest_sha256", json!(null)),
        ("step9_manifest_sha256", json!("ab".repeat(32))),
        ("copies", json!([copies[0], copies[1]])),
        (
            "copies",
            json!([copies[0], copies[1], copies[2], copies[2]]),
        ),
    ] {
        let mut bad = report.clone();
        bad["checks"][1]["details"][field] = value;
        assert!(!pin.supports(&bad));
    }
    for (field, value) in [("objects", json!(0)), ("backup_id", json!("ledger-2"))] {
        let mut bad = report.clone();
        bad["checks"][1]["details"]["copies"][2][field] = value;
        assert!(!pin.supports(&bad));
    }
}

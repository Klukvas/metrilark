//! A pre-incident pair of immutable backup manifests independent of the
//! HTTP server. The first daily read can fail without moving either edge.
use super::*;
use metrilark_metering::HourlyEvidenceRequest;
use metrilark_ops::backup::{
    ledger::PlannedLedger,
    manifest::{DoneManifest, Store, done_key as copy_done, start_key},
    plan::PlanPoint,
};
use metrilark_storage::backup_store::{BucketFuture, ManifestHistory, ManifestSink};
use std::collections::BTreeMap;

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct History(pub(super) BTreeMap<String, Vec<u8>>);
impl ManifestSink for History {
    fn get<'a>(&'a self, key: &'a str) -> BucketFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move { Ok(self.0.get(key).cloned()) })
    }
    fn put_new<'a>(&'a self, _: &'a str, _: Vec<u8>) -> BucketFuture<'a, ()> {
        panic!("read-only fixture")
    }
    fn list<'a>(&'a self, _: &'a str) -> BucketFuture<'a, Vec<String>> {
        panic!("fixed keys only")
    }
}
impl ManifestHistory for History {
    fn first_version<'a>(&'a self, key: &'a str) -> BucketFuture<'a, Option<Vec<u8>>> {
        self.get(key)
    }
}

// Only the first selection can list. The History used for restart still
// panics on any attempt to replace the original selection.
struct Catalog<'a>(&'a History, &'a [NaiveDate]);

impl ManifestSink for Catalog<'_> {
    fn get<'a>(&'a self, key: &'a str) -> BucketFuture<'a, Option<Vec<u8>>> {
        self.0.get(key)
    }
    fn put_new<'a>(&'a self, _: &'a str, _: Vec<u8>) -> BucketFuture<'a, ()> {
        panic!("read-only catalog")
    }
    fn list<'a>(&'a self, prefix: &'a str) -> BucketFuture<'a, Vec<String>> {
        assert_eq!(prefix, "manifests/ledger/");
        Box::pin(async move { Ok(self.0.0.keys().cloned().collect()) })
    }
}
impl ManifestHistory for Catalog<'_> {
    fn first_version<'a>(&'a self, key: &'a str) -> BucketFuture<'a, Option<Vec<u8>>> {
        self.get(key)
    }
}
use metrilark_storage::backup_store::{ObjectDigest, VersionedSource};
impl VersionedSource for Catalog<'_> {
    fn digest_version<'a>(
        &'a self,
        key: &'a str,
        version: Option<&'a str>,
    ) -> BucketFuture<'a, Option<ObjectDigest>> {
        assert_eq!(version, Some("first"));
        Box::pin(async move {
            let (code, _, body) = reply(self.1, &format!("/restore/{key}"), Fault::None);
            assert_eq!(code, "200 OK");
            Ok(Some(ObjectDigest {
                key: key.to_string(),
                version_id: version.map(str::to_owned),
                size: body.len() as u64,
                sha256: Sha256::digest(body.as_bytes()).into(),
            }))
        })
    }
}

pub(crate) async fn selected(request: &HourlyEvidenceRequest, days: &[NaiveDate]) -> PlannedLedger {
    let (evidence, _) = history(request, days);
    let at = days
        .last()
        .unwrap()
        .succ_opt()
        .unwrap()
        .and_hms_opt(4, 0, 0)
        .unwrap()
        .and_utc();
    let catalog = Catalog(&evidence, days);
    PlannedLedger::select(&catalog, &catalog, at, at)
        .await
        .unwrap()
}

pub(crate) fn history(request: &HourlyEvidenceRequest, days: &[NaiveDate]) -> (History, PlanPoint) {
    let id = "pre-incident";
    let at = days
        .last()
        .unwrap()
        .succ_opt()
        .unwrap()
        .and_hms_opt(4, 0, 0)
        .unwrap()
        .and_utc();
    let mut objects = vec![];
    for day in days {
        for key in [object_key(*day), done_key(*day)] {
            let (code, _, body) = reply(days, &format!("/restore/{key}"), Fault::None);
            assert_eq!(code, "200 OK");
            objects.push(json!({"key":key,"version_id":"first","size":body.len(),"sha256":format!("{:x}",Sha256::digest(body.as_bytes()))}));
        }
    }
    let origin = json!({"dataset_id":request.dataset_id,"activation_id":request.activation_id,"epoch":request.epoch});
    let mut meta = origin.clone();
    meta["generation"] = json!(1);
    let mut cursor = origin.clone();
    cursor["registry_seq"] = json!(0);
    cursor["certificate_kind"] = json!("processed");
    let mut ledger = origin;
    ledger["sealed_until"] = json!(at - Duration::hours(5));
    let done:DoneManifest=serde_json::from_value(json!({
        "backup_id":id,"store":"ledger","tool":"test","tool_version":"1","app_git_sha":"01234567",
        "started_at":at-Duration::minutes(1),"finished_at":at,"expires_at":at+Store::Ledger.lifetime(),
        "details":{"archive_from":days.first().unwrap(),"archive_through":days.last().unwrap()},
        "cursors":{"journal":{"meta":meta,"cursor":cursor},"ledger_cursor":ledger,"registry":{}},
        "objects":objects,"salt_excluded":true
    })).unwrap();
    let bytes = serde_json::to_vec(&done).unwrap();
    let point: PlanPoint = serde_json::from_slice(&bytes).unwrap();
    let evidence = History(BTreeMap::from([
        (
            start_key(Store::Ledger, id),
            serde_json::to_vec(&done.start).unwrap(),
        ),
        (copy_done(Store::Ledger, id), bytes),
    ]));
    (evidence, point)
}

pub(crate) async fn reopen(
    node: &metrilark_ops::host::Node,
    request: &HourlyEvidenceRequest,
    days: &[NaiveDate],
    store: &metrilark_storage::ledger_archive::S3LedgerArchive,
) -> Result<metrilark_ops::host::cut_store::selection::Retained, metrilark_ops::host::HostError> {
    let (history, _) = history(request, days);
    let versions = Catalog(&history, days);
    metrilark_ops::host::cut_store::selection::reopen(
        node,
        request.operation_id,
        &history,
        &versions,
        store,
    )
    .await
}

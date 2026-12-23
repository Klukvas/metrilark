//! Check 1 over the real SDK against a loopback versioned S3 stub: one
//! evidence bucket and one bucket per store, as a split
//! `METRILARK__BACKUP_SOURCE_{PG,CH,LEDGER}__*` names them. The environment is
//! `staging-local`. A versioned stub must be read by version; a Garage-like
//! stub (no versions, 501 on version listings) passes only with the explicit
//! single-version stand key, and says so in the result. No container.
use chrono::{TimeZone, Utc};
use metrilark_ops::backup::manifest::{ObjectEntry, Store, done_key, sha256_hex};
use metrilark_ops::restore::verify::{Outcome, run_copy_sha256_by_store};
use metrilark_storage::backup_store::{S3Bucket, VerifyHistory, VersionedSource};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const EVIDENCE: &str = "evidence";
const STORES: [Store; 3] = [Store::Pg, Store::Ch, Store::Ledger];
const XML: &str = "Content-Type: application/xml\r\n";

fn bucket_of(store: Store) -> String {
    format!("copies-{}", store.as_str())
}

fn backup_id(store: Store) -> String {
    format!("{}-2031-03-04", store.as_str())
}

/// `None` body: a delete marker.
#[derive(Clone)]
struct Version {
    id: String,
    body: Option<Vec<u8>>,
    hour: i64,
}

impl Version {
    fn modified(&self) -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2031, 3, 4, 0, 0, 0).single().unwrap()
            + chrono::Duration::hours(self.hour)
    }
}

/// `(bucket, key)` → versions, oldest first.
type Objects = BTreeMap<(String, String), Vec<Version>>;

struct Stub {
    port: u16,
    objects: Arc<Mutex<Objects>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Stub {
    fn start(objects: Objects) -> Self {
        Self::serve(objects, true)
    }

    /// Like the stand's single-node Garage: one version per key, no
    /// version ids, and 501 NotImplemented on ListObjectVersions.
    fn garage(objects: Objects) -> Self {
        Self::serve(objects, false)
    }

    fn serve(objects: Objects, versioning: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let objects = Arc::new(Mutex::new(objects));
        let served = objects.clone();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.unwrap();
                if !answer(&stream, &served.lock().unwrap(), versioning) {
                    break;
                }
            }
        });
        Self {
            port,
            objects,
            thread: Some(thread),
        }
    }

    fn edit(&self, store: Store, key: &str, change: impl FnOnce(&mut Vec<Version>)) {
        let mut objects = self.objects.lock().unwrap();
        let bucket = if key.starts_with("manifests/") {
            EVIDENCE.to_owned()
        } else {
            bucket_of(store)
        };
        change(objects.get_mut(&(bucket, key.to_owned())).unwrap());
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        let result = self.thread.take().unwrap().join();
        if !std::thread::panicking() {
            result.unwrap();
        }
    }
}

/// One request per connection. `false` on the shutdown connection.
fn answer(stream: &TcpStream, objects: &Objects, versioning: bool) -> bool {
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    if reader.read_line(&mut first).unwrap() == 0 {
        return false;
    }
    for line in reader.by_ref().lines() {
        if line.unwrap().is_empty() {
            break;
        }
    }
    let mut parts = first.split_whitespace();
    assert_eq!(parts.next(), Some("GET"), "check 1 only reads");
    let target = parts.next().unwrap();
    let (code, headers, body) = if versioning {
        route(target, objects)
    } else {
        garage_route(target, objects)
    };
    let mut writer = stream;
    write!(
        writer,
        "HTTP/1.1 {code}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",
        body.len()
    )
    .unwrap();
    writer.write_all(&body).unwrap();
    true
}

type Reply = (&'static str, String, Vec<u8>);

fn not_found(code: &str) -> Reply {
    let body = format!("<Error><Code>{code}</Code></Error>").into_bytes();
    ("404 Not Found", XML.to_owned(), body)
}

fn decode(value: &str) -> String {
    value.replace("%2F", "/").replace("%2f", "/")
}

/// `(bucket, key, query parameters)` of a path-style request.
fn parse(target: &str) -> (&str, &str, BTreeMap<&str, &str>) {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let params = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
        .collect();
    let path = path.strip_prefix('/').unwrap();
    let (bucket, key) = path.split_once('/').unwrap_or((path, ""));
    (bucket, key, params)
}

fn garage_route(target: &str, objects: &Objects) -> Reply {
    let (bucket, key, params) = parse(target);
    if params.contains_key("versions") {
        let body = b"<Error><Code>NotImplemented</Code></Error>".to_vec();
        return ("501 Not Implemented", XML.to_owned(), body);
    }
    assert!(
        !params.contains_key("versionId"),
        "Garage has no version ids"
    );
    if params.get("list-type") == Some(&"2") {
        let key = decode(params["prefix"]);
        let current = objects.get(&(bucket.to_owned(), key.clone()));
        let entry = current.and_then(|versions| versions.last()).map(|version| {
            format!(
                "<Contents><Key>{key}</Key><LastModified>{}</LastModified><Size>{}</Size></Contents>",
                version.modified().format("%Y-%m-%dT%H:%M:%SZ"),
                version.body.as_ref().unwrap().len()
            )
        });
        let xml = format!(
            "<ListBucketResult><Name>{bucket}</Name><Prefix>{key}</Prefix><KeyCount>{}</KeyCount><IsTruncated>false</IsTruncated>{}</ListBucketResult>",
            usize::from(entry.is_some()),
            entry.unwrap_or_default()
        );
        return ("200 OK", XML.to_owned(), xml.into_bytes());
    }
    match objects
        .get(&(bucket.to_owned(), decode(key)))
        .and_then(|versions| versions.last())
    {
        Some(version) => (
            "200 OK",
            format!(
                "Last-Modified: {}\r\n",
                version.modified().format("%a, %d %b %Y %H:%M:%S GMT")
            ),
            version.body.clone().unwrap(),
        ),
        None => not_found("NoSuchKey"),
    }
}

fn route(target: &str, objects: &Objects) -> Reply {
    let (bucket, key, params) = parse(target);
    assert!(!params.contains_key("list-type"), "only version reads");
    if params.contains_key("versions") {
        assert!(key.is_empty());
        return listing(bucket, &decode(params["prefix"]), objects);
    }
    let versions = objects
        .get(&(bucket.to_owned(), decode(key)))
        .map(Vec::as_slice)
        .unwrap_or_default();
    let wanted = match params.get("versionId") {
        Some(id) => versions.iter().find(|version| version.id == *id),
        None => versions.last(),
    };
    let Some(version) = wanted else {
        return not_found(if versions.is_empty() {
            "NoSuchKey"
        } else {
            "NoSuchVersion"
        });
    };
    let identity = format!(
        "x-amz-version-id: {}\r\nLast-Modified: {}\r\n",
        version.id,
        version.modified().format("%a, %d %b %Y %H:%M:%S GMT")
    );
    match &version.body {
        Some(body) => ("200 OK", identity, body.clone()),
        None => (
            "405 Method Not Allowed",
            format!("{identity}x-amz-delete-marker: true\r\n{XML}"),
            b"<Error><Code>MethodNotAllowed</Code></Error>".to_vec(),
        ),
    }
}

/// ListObjectVersions of one exact key, newest first, in one page.
fn listing(bucket: &str, key: &str, objects: &Objects) -> Reply {
    let versions = objects
        .get(&(bucket.to_owned(), key.to_owned()))
        .map(Vec::as_slice)
        .unwrap_or_default();
    let entries: String = versions
        .iter()
        .rev()
        .enumerate()
        .map(|(position, version)| {
            let common = format!(
                "<Key>{key}</Key><VersionId>{}</VersionId><IsLatest>{}</IsLatest><LastModified>{}</LastModified>",
                version.id,
                position == 0,
                version.modified().format("%Y-%m-%dT%H:%M:%SZ")
            );
            match &version.body {
                Some(body) => format!("<Version>{common}<Size>{}</Size></Version>", body.len()),
                None => format!("<DeleteMarker>{common}</DeleteMarker>"),
            }
        })
        .collect();
    let xml = format!(
        "<ListVersionsResult><Name>{bucket}</Name><Prefix>{key}</Prefix><IsTruncated>false</IsTruncated>{entries}</ListVersionsResult>"
    );
    ("200 OK", XML.to_owned(), xml.into_bytes())
}

fn object_key(store: Store, part: usize) -> String {
    format!("{}/{}/part-{part}.enc", store.as_str(), backup_id(store))
}

fn stored(id: &str, body: &[u8], hour: i64) -> Version {
    Version {
        id: id.to_owned(),
        body: Some(body.to_vec()),
        hour,
    }
}

/// Three non-empty copies with two objects each, both re-uploaded once after
/// the copy: the manifest names the first version, the current one differs.
fn copies() -> Objects {
    let mut objects = single_version_copies();
    for ((bucket, key), versions) in objects.iter_mut() {
        if bucket == EVIDENCE {
            let mut done: serde_json::Value =
                serde_json::from_slice(versions[0].body.as_ref().unwrap()).unwrap();
            for (part, entry) in done["objects"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .enumerate()
            {
                entry["version_id"] = json!(format!("v-{part}-a"));
            }
            versions[0].body = Some(serde_json::to_vec(&done).unwrap());
        } else {
            let part = key.rsplit_once("part-").unwrap().1.trim_end_matches(".enc");
            versions[0].id = format!("v-{part}-a");
            versions.push(stored(&format!("v-{part}-b"), b"later upload", 2));
        }
    }
    objects
}

/// The same copies as Garage holds them: one version per key, manifest
/// entries without a version id.
fn single_version_copies() -> Objects {
    let mut objects = Objects::new();
    for store in STORES {
        let mut entries = Vec::new();
        for part in 0..2 {
            let key = object_key(store, part);
            let body = format!("ciphertext of {key}").into_bytes();
            entries.push(ObjectEntry {
                key: key.clone(),
                version_id: None,
                size: body.len() as u64,
                sha256: sha256_hex(&Sha256::digest(&body).into()),
            });
            objects.insert((bucket_of(store), key), vec![stored("current", &body, 1)]);
        }
        let done = json!({"backup_id": backup_id(store), "store": store, "objects": entries});
        objects.insert(
            (EVIDENCE.to_owned(), done_key(store, &backup_id(store))),
            vec![stored("done-1", &serde_json::to_vec(&done).unwrap(), 3)],
        );
    }
    objects
}

/// Key files: a deployed environment refuses inline keys.
struct Keys(PathBuf);

impl Keys {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("mlk-s4-check1-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        for name in ["id", "secret"] {
            std::fs::write(dir.join(name), Uuid::new_v4().to_string()).unwrap();
        }
        Self(dir)
    }

    fn settings<T: serde::de::DeserializeOwned>(&self, port: u16, bucket: &str) -> T {
        serde_json::from_value(json!({
            "endpoint": format!("http://127.0.0.1:{port}"), "bucket": bucket,
            "region": "us-east-1",
            "access_key_id": {"file": self.0.join("id")},
            "secret_access_key": {"file": self.0.join("secret")},
        }))
        .unwrap()
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

/// The CLI's constructors on staging-local without the stand key.
async fn check(stub: &Stub) -> Outcome {
    check_with(stub, None).await
}

/// `stand_key`: the raw `METRILARK__RESTORE_VERIFY__SINGLE_VERSION_STAND`.
async fn check_with(stub: &Stub, stand_key: Option<&str>) -> Outcome {
    let keys = Keys::new();
    let env = serde_json::from_value(json!("staging-local")).unwrap();
    let history = VerifyHistory::from_setting(stand_key, env).unwrap();
    let evidence =
        S3Bucket::verify_evidence(&keys.settings(stub.port, EVIDENCE), env, history).unwrap();
    let sources: Vec<S3Bucket> = STORES
        .iter()
        .map(|store| {
            let settings = keys.settings(stub.port, &bucket_of(*store));
            S3Bucket::verify_source(&settings, env, history).unwrap()
        })
        .collect();
    let copies: Vec<(Store, String)> = STORES.iter().map(|s| (*s, backup_id(*s))).collect();
    let sources: Vec<&dyn VersionedSource> = sources.iter().map(|s| s as _).collect();
    let by_store = |store: Store| sources[STORES.iter().position(|s| *s == store).unwrap()];
    run_copy_sha256_by_store(&evidence, by_store, &copies).await
}

fn failed_code(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Failed { code, .. } | Outcome::Unavailable { code } => code,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn copy_sha256_passes_on_three_versioned_copies() {
    let stub = Stub::start(copies());
    let Outcome::Passed(details) = check(&stub).await else {
        panic!("check 1 did not pass");
    };
    let rows = details["copies"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row["objects"] == 2));
    assert_eq!(details["history"], "versioned");
}

#[tokio::test]
async fn copy_sha256_uses_the_first_of_two_done_versions() {
    let stub = Stub::start(copies());
    let key = done_key(Store::Ch, &backup_id(Store::Ch));
    stub.edit(Store::Ch, &key, |versions| {
        let mut later: serde_json::Value =
            serde_json::from_slice(versions[0].body.as_ref().unwrap()).unwrap();
        later["objects"][0]["sha256"] = json!(sha256_hex(&[0; 32]));
        versions.push(stored("done-2", &serde_json::to_vec(&later).unwrap(), 4));
    });
    let outcome = check(&stub).await;
    assert!(outcome.passed(), "{outcome:?}");
}

#[tokio::test]
async fn copy_sha256_single_version_stand_passes_only_with_the_key() {
    let stub = Stub::garage(single_version_copies());
    let Outcome::Passed(details) = check_with(&stub, Some("true")).await else {
        panic!("the explicit stand exception did not pass");
    };
    assert_eq!(details["history"], "single_version_stand");
    assert_eq!(details["copies"].as_array().unwrap().len(), 3);
}

/// Without the key the stand is read by version, and a store that answers
/// 501 NotImplemented to a version listing is not reported as retryable.
#[tokio::test]
async fn copy_sha256_versions_unsupported_without_the_stand_key() {
    let stub = Stub::garage(single_version_copies());
    for key in [None, Some("false"), Some("yes")] {
        let outcome = check_with(&stub, key).await;
        assert!(
            matches!(outcome, Outcome::Unavailable { .. }),
            "{outcome:?}"
        );
        assert_eq!(failed_code(&outcome), "backup_bucket_versions_unsupported");
    }
}

#[tokio::test]
async fn copy_sha256_changed_byte_is_a_mismatch() {
    let stub = Stub::start(copies());
    stub.edit(Store::Ch, &object_key(Store::Ch, 1), |versions| {
        versions[0].body.as_mut().unwrap()[0] ^= 1;
    });
    let outcome = check(&stub).await;
    assert!(matches!(outcome, Outcome::Failed { .. }));
    assert_eq!(failed_code(&outcome), "copy_sha256_mismatch");
}

#[tokio::test]
async fn copy_sha256_deleted_version_is_missing() {
    let stub = Stub::start(copies());
    stub.edit(Store::Ledger, &object_key(Store::Ledger, 0), |versions| {
        versions.remove(0);
    });
    let outcome = check(&stub).await;
    assert!(matches!(outcome, Outcome::Failed { .. }));
    assert_eq!(failed_code(&outcome), "copy_object_missing");
}

#[tokio::test]
async fn copy_sha256_without_a_done_version_is_missing() {
    let stub = Stub::start(copies());
    stub.edit(
        Store::Pg,
        &done_key(Store::Pg, &backup_id(Store::Pg)),
        Vec::clear,
    );
    let outcome = check(&stub).await;
    assert!(matches!(outcome, Outcome::Failed { .. }));
    assert_eq!(failed_code(&outcome), "done_manifest_missing");
}

#[tokio::test]
async fn copy_sha256_entry_without_version_is_refused_when_deployed() {
    let mut objects = copies();
    let done = (
        EVIDENCE.to_owned(),
        done_key(Store::Pg, &backup_id(Store::Pg)),
    );
    let version = &mut objects.get_mut(&done).unwrap()[0];
    let mut manifest: serde_json::Value =
        serde_json::from_slice(version.body.as_ref().unwrap()).unwrap();
    manifest["objects"][0]["version_id"] = serde_json::Value::Null;
    version.body = Some(serde_json::to_vec(&manifest).unwrap());
    let stub = Stub::start(objects);
    let outcome = check(&stub).await;
    assert!(matches!(outcome, Outcome::Unavailable { .. }));
    assert_eq!(failed_code(&outcome), "backup_bucket_rejected");
}

#[tokio::test]
async fn copy_sha256_delete_marker_on_the_manifest_is_refused() {
    let stub = Stub::start(copies());
    let key = done_key(Store::Ch, &backup_id(Store::Ch));
    stub.edit(Store::Ch, &key, |versions| {
        versions.push(Version {
            id: "gone".into(),
            body: None,
            hour: 4,
        });
    });
    let outcome = check(&stub).await;
    assert!(matches!(outcome, Outcome::Unavailable { .. }));
    assert_eq!(failed_code(&outcome), "backup_bucket_rejected");
}

#[tokio::test]
async fn copy_sha256_recorded_delete_marker_is_refused() {
    let stub = Stub::start(copies());
    stub.edit(Store::Pg, &object_key(Store::Pg, 1), |versions| {
        versions[0].body = None;
    });
    let outcome = check(&stub).await;
    assert!(matches!(outcome, Outcome::Unavailable { .. }));
    assert_eq!(failed_code(&outcome), "backup_bucket_rejected");
}

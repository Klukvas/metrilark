//! Installed restore verifier against isolated, read-only S3 responses.
//! PG and CH share object names and versions, but have distinct bytes.
//! The ledger uses the frozen archive from before database replacement.
use super::*;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::thread::JoinHandle;

const COPIES: [(&str, &str); 3] = [
    ("pg", "pg-test"),
    ("ch", "checkpoint-test"),
    ("ledger", "isolated"),
];
const PARTS: [&str; 2] = ["base/first", "base/second"];
const BUCKETS: [(&str, &str); 5] = [
    ("EVIDENCE", "proof"),
    ("SOURCE_PG", "pg"),
    ("SOURCE_CH", "ch"),
    ("SOURCE_LEDGER", "ledger"),
    ("SOURCE", "shared"),
];

fn payload(store: &str, key: &str) -> Vec<u8> {
    format!("local restore {store}/{key}\n").into_bytes()
}

pub(super) fn entries(store: &str) -> Value {
    Value::Array(PARTS.into_iter().map(|key|{
        let bytes=payload(store,key);
        json!({"key":key,"version_id":"v1","size":bytes.len(),"sha256":format!("{:x}",Sha256::digest(&bytes))})
    }).collect())
}

pub(super) struct Archive {
    start: Vec<u8>,
    original: Vec<u8>,
    newer: Vec<u8>,
    objects: Vec<(String, Vec<u8>)>,
}

impl Archive {
    pub(super) async fn load(port: u16) -> std::sync::Arc<Self> {
        use metrilark_metering::archive::ArchiveStore;
        use metrilark_ops::backup::manifest::DoneManifest;
        use metrilark_storage::backup_store::ManifestHistory;
        let clients = crate::archive_bucket::Clients::new(port);
        let read = async |id: &str| {
            clients
                .evidence
                .first_version(&format!("manifests/ledger/{id}.done.json"))
                .await
                .unwrap()
                .unwrap()
        };
        let start = clients
            .evidence
            .first_version("manifests/ledger/isolated.start.json")
            .await
            .unwrap()
            .unwrap();
        let original = read("isolated").await;
        let newer = read("isolated-next").await;
        let done: DoneManifest = serde_json::from_slice(&original).unwrap();
        assert_ne!(original, newer);
        assert_eq!(done.objects.len(), 28);
        let mut objects = Vec::new();
        for entry in done.objects {
            assert_eq!(entry.version_id.as_deref(), Some("first"));
            let bytes = clients.archive.get(&entry.key).await.unwrap().unwrap();
            assert_eq!(format!("{:x}", Sha256::digest(&bytes)), entry.sha256);
            objects.push((entry.key, bytes));
        }
        std::sync::Arc::new(Self {
            start,
            original,
            newer,
            objects,
        })
    }
}

// Only the registered comparison asks for original versions and current
// bytes again. Serve both from the same frozen objects as the copy check.
fn registered(
    archive: &Archive,
    bucket: &str,
    key: &str,
    query: &str,
) -> (&'static str, &'static str, Vec<u8>) {
    const VERSION: &str =
        "x-amz-version-id: first\r\nLast-Modified: Thu, 01 Jan 2026 02:00:00 GMT\r\n";
    let prefix = query
        .split('&')
        .find_map(|q| q.strip_prefix("prefix="))
        .map(|k| k.replace("%2F", "/").replace("%2f", "/"));
    let name = prefix.as_deref().unwrap_or(key);
    let bytes = match (bucket, name) {
        ("proof", "manifests/ledger/isolated.start.json") => &archive.start,
        ("proof", "manifests/ledger/isolated.done.json") => &archive.original,
        ("ledger", _) => &archive.objects.iter().find(|(k, _)| k == name).unwrap().1,
        _ => panic!("unexpected comparison key {name}"),
    };
    if prefix.is_some() {
        assert!(query.contains("versions") && key.is_empty());
        let xml = format!(
            "<ListVersionsResult><Name>{bucket}-copy</Name><Prefix>{name}</Prefix><IsTruncated>false</IsTruncated><Version><Key>{name}</Key><VersionId>first</VersionId><IsLatest>true</IsLatest><LastModified>2026-01-01T02:00:00Z</LastModified><Size>{}</Size></Version></ListVersionsResult>",
            bytes.len()
        );
        return (
            "200 OK",
            "Content-Type: application/xml\r\n",
            xml.into_bytes(),
        );
    }
    assert!(!query.contains("versionId=") || query.contains("versionId=first"));
    ("200 OK", VERSION, bytes.clone())
}

fn ledger_id(case: &str) -> &'static str {
    if case == "newer" {
        "isolated-next"
    } else {
        "isolated"
    }
}

fn manifests(case: &str) -> Vec<(String, Value)> {
    COPIES
        .into_iter()
        .map(|(store, id)| {
            if store == "ledger" {
                return (
                    format!("manifests/ledger/{}.done.json", ledger_id(case)),
                    json!({"store":store}),
                );
            }
            let body = if store == "ch" {
                checkpoint::manifest()
            } else {
                json!({"store":store,"backup_id":id,"objects":entries(store)})
            };
            (format!("manifests/{store}/{id}.done.json"), body)
        })
        .collect()
}

pub(super) struct Copies {
    archive: std::sync::Arc<Archive>,
    port: u16,
    files: Vec<String>,
    task: Option<JoinHandle<Vec<String>>>,
}

impl Copies {
    pub(super) fn start(
        child: &mut Operator,
        case: &str,
        archive: std::sync::Arc<Archive>,
        mut barrier: Option<tokio::sync::oneshot::Sender<std::sync::mpsc::Sender<()>>>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut files = Vec::new();
        let mut access = Vec::new();
        if case != "verify" {
            child.args(["--pg", "pg-test", "--ledger", ledger_id(case)]);
            for (section, bucket) in BUCKETS {
                if case == "invalid" && bucket == "ledger" {
                    continue;
                }
                let prefix = format!("METRILARK__BACKUP_{section}__");
                child
                    .env(
                        format!("{prefix}ENDPOINT"),
                        format!("http://127.0.0.1:{port}"),
                    )
                    .env(format!("{prefix}BUCKET"), format!("{bucket}-copy"))
                    .env(format!("{prefix}REGION"), "us-east-1");
                for key in ["ACCESS_KEY_ID", "SECRET_ACCESS_KEY"] {
                    let path = format!("/run/secrets/verify-{section}-{key}");
                    let value = Uuid::new_v4().simple().to_string();
                    install(&path, &value);
                    child.env(format!("{prefix}{key}__FILE"), &path);
                    files.push(path);
                    if key == "ACCESS_KEY_ID" {
                        access.push((bucket, value));
                    }
                }
            }
        }
        let case = case.to_owned();
        let docs = manifests(&case);
        let saved = archive.clone();
        let task = std::thread::spawn(move || {
            let mut visits = Vec::new();
            for stream in listener.incoming() {
                let mut socket = stream.unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&socket);
                let mut first = String::new();
                if reader.read_line(&mut first).unwrap() == 0 {
                    break;
                }
                let mut request = first.split_whitespace();
                assert_eq!(request.next(), Some("GET"));
                let target = request.next().unwrap();
                let (path, query) = target.split_once('?').unwrap_or((target, ""));
                let (bucket, key) = path.strip_prefix('/').unwrap().split_once("-copy").unwrap();
                let key = key.trim_start_matches('/');
                let (_, expected) = access.iter().find(|(b, _)| *b == bucket).unwrap();
                let mut signed = false;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    if line.to_ascii_lowercase().starts_with("authorization:") {
                        assert!(!signed);
                        signed = line.contains(&format!("Credential={expected}/"));
                    }
                }
                assert!(
                    signed && bucket != "shared",
                    "unexpected credentials or shared fallback"
                );
                // Only the parent changes the disposable CP. Hold the first
                // evidence response until its change is visible to the second read.
                if let Some(ready) = barrier.take() {
                    let (resume, wait) = std::sync::mpsc::channel();
                    ready.send(resume).unwrap();
                    wait.recv_timeout(Duration::from_secs(3)).unwrap();
                }
                let (status, extra, body) = if case == "repair"
                    && visits
                        .iter()
                        .filter(|v: &&String| v.starts_with("ledger/"))
                        .count()
                        == saved.objects.len()
                {
                    registered(&saved, bucket, key, query)
                } else if bucket == "proof" {
                    proof(&docs, &case, key, query, &mut visits, &saved)
                } else if bucket == "ledger" {
                    assert!(query.split('&').any(|p| p == "versionId=first"));
                    visits.push(format!("ledger/{key}"));
                    if case == "damage" && key == saved.objects[0].0 {
                        (
                            "404 Not Found",
                            "",
                            b"<Error><Code>NoSuchVersion</Code></Error>".to_vec(),
                        )
                    } else {
                        let (_, bytes) = saved.objects.iter().find(|(k, _)| k == key).unwrap();
                        ("200 OK", "x-amz-version-id: first\r\n", bytes.clone())
                    }
                } else {
                    assert!(COPIES.iter().any(|(store, _)| *store == bucket));
                    assert!(PARTS.contains(&key));
                    assert!(query.split('&').any(|p| p == "versionId=v1"));
                    visits.push(format!("{bucket}/{key}"));
                    let mut bytes = payload(bucket, key);
                    if case == "damage" && bucket == "pg" && key == PARTS[1] {
                        bytes[0] ^= 1;
                    }
                    let version = if case == "dimensions" && bucket == "ch" && key == PARTS[0] {
                        "x-amz-version-id: v2\r\n"
                    } else {
                        "x-amz-version-id: v1\r\n"
                    };
                    ("200 OK", version, bytes)
                };
                write!(
                    socket,
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n",
                    body.len()
                )
                .unwrap();
                socket.write_all(&body).unwrap();
            }
            visits
        });
        Self {
            archive,
            port,
            files,
            task: Some(task),
        }
    }

    pub(super) fn check(mut self, check: &Value, case: &str, out: &str, err: &str) {
        for path in &self.files {
            let value = fs::read_to_string(path).unwrap();
            assert!(!out.contains(&value) && !err.contains(&value));
        }
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        let visits = self.task.take().unwrap().join().unwrap();
        let mut expected = Vec::new();
        if !matches!(case, "verify" | "invalid") {
            for ((store, _), (key, _)) in COPIES.into_iter().zip(manifests(case)) {
                expected.push(format!("list/{key}"));
                if store == "ch" && case == "bad-list" {
                    break;
                }
                expected.push(key);
                if store == "ledger" {
                    if !matches!(case, "newer" | "rewritten") {
                        expected.extend(
                            self.archive
                                .objects
                                .iter()
                                .map(|(key, _)| format!("ledger/{key}")),
                        );
                    }
                    continue;
                }
                if store == "ch" && matches!(case, "manifest" | "swapped") {
                    continue;
                }
                expected.push(format!("{store}/{}", PARTS[0]));
                if store == "ch" && case == "dimensions" {
                    break;
                }
                expected.push(format!("{store}/{}", PARTS[1]));
            }
        }
        assert_eq!(visits, expected, "{check}");
        match case {
            "verify" => {
                assert_eq!(check["code"], "copies_not_given");
                assert_eq!(check["details"]["missing"], json!(["pg", "ledger"]));
            }
            "invalid" => {
                assert_eq!(check["outcome"], "unavailable");
                assert_eq!(
                    check["code"], "backup_bucket_configuration_invalid",
                    "{check}"
                );
            }
            "manifest" | "swapped" => {
                assert_eq!(check["code"], "done_manifest_invalid", "{check}");
                assert_eq!(
                    check["details"]["copies"],
                    json!([{"store":"ch","backup_id":"checkpoint-test","problem":"done_manifest_invalid","keys":[]}])
                );
            }
            "newer" | "rewritten" => {
                assert_eq!(check["code"], "done_manifest_invalid", "{check}");
                assert_eq!(
                    check["details"]["copies"],
                    json!([{"store":"ledger","backup_id":ledger_id(case),"problem":"done_manifest_invalid","keys":[]}])
                );
            }
            "damage" => {
                assert_eq!(check["outcome"], "failed");
                assert_eq!(
                    check["details"]["copies"],
                    json!([
                        {"store":"pg","backup_id":"pg-test","problem":"copy_sha256_mismatch","keys":[PARTS[1]]},
                        {"store":"ledger","backup_id":"isolated","problem":"copy_object_missing","keys":[self.archive.objects[0].0]}
                    ])
                );
            }
            "dimensions" | "bad-list" => {
                assert_eq!(check["outcome"], "unavailable");
                assert_eq!(check["code"], "backup_bucket_rejected");
            }
            "repair" | "untrusted" | "shift" | "window" | "extra-org" | "swap-org"
            | "during-org" => {
                assert_eq!(check["outcome"], "passed", "{check}");
                assert_eq!(
                    check["details"]["step9_manifest_sha256"],
                    format!("{:x}", Sha256::digest(&self.archive.original))
                );
                let raw = serde_json::to_vec(&checkpoint::manifest()).unwrap();
                assert_eq!(
                    check["details"]["step12_manifest_sha256"],
                    format!("{:x}", Sha256::digest(raw))
                );
                assert_eq!(
                    check["details"]["copies"],
                    json!(
                        COPIES.map(|(store, id)| json!({"store":store,"backup_id":id,"objects":if store=="ledger"{28}else{2}}))
                    )
                );
            }
            _ => panic!("unexpected copy case"),
        }
    }
}

fn proof(
    docs: &[(String, Value)],
    case: &str,
    key: &str,
    query: &str,
    visits: &mut Vec<String>,
    archive: &Archive,
) -> (&'static str, &'static str, Vec<u8>) {
    let prefix = query
        .split('&')
        .find_map(|p| p.strip_prefix("prefix="))
        .map(|k| k.replace("%2F", "/").replace("%2f", "/"));
    let (path, doc) = docs
        .iter()
        .find(|(path, _)| path == prefix.as_deref().unwrap_or(key))
        .unwrap();
    let body = if prefix.is_some() {
        assert!(query.contains("list-type=2") && key.is_empty());
        visits.push(format!("list/{path}"));
        let end = if case == "bad-list" && doc["store"] == "ch" {
            ""
        } else {
            "<IsTruncated>false</IsTruncated>"
        };
        format!("<ListBucketResult>{end}<Contents><Key>{path}</Key><LastModified>2026-01-02T00:00:00Z</LastModified></Contents></ListBucketResult>").into_bytes()
    } else {
        visits.push(path.clone());
        if doc["store"] == "ledger" {
            let raw = match case {
                "newer" => archive.newer.clone(),
                "rewritten" => {
                    let mut raw = archive.original.clone();
                    raw.push(b' ');
                    raw
                }
                _ => archive.original.clone(),
            };
            return ("200 OK", "", raw);
        }
        let mut reply = doc.clone();
        if case == "manifest" && doc["store"] == "ch" {
            reply["backup_id"] = json!("another-copy");
        }
        if case == "swapped" && doc["store"] == "ch" {
            // Same id and every object still hashes correctly, but this
            // was not the checkpoint replayed at step 12.
            reply["details"]["ingest_checkpoint"]["journal_seq"] = json!(203);
        }
        serde_json::to_vec(&reply).unwrap()
    };
    ("200 OK", "", body)
}

impl Drop for Copies {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            let _ = TcpStream::connect(("127.0.0.1", self.port));
            let _ = task.join();
        }
        for file in &self.files {
            let _ = fs::remove_file(file);
        }
    }
}

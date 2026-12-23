//! Private versioned HTTP stand. Only the producer can change the
//! responses. The replacement process sees the ordinary read protocols.
use super::*;
use metrilark_storage::{backup_store::S3Bucket, ledger_archive::S3LedgerArchive};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

pub(super) struct Clients {
    pub archive: Arc<S3LedgerArchive>,
    pub evidence: S3Bucket,
    pub versions: S3Bucket,
}

impl Clients {
    pub fn new(port: u16) -> Self {
        let mut settings = json!({
            "endpoint":format!("http://127.0.0.1:{port}"),"bucket":"restore",
            "region":"us-east-1","access_key_id":{"value":Uuid::new_v4()},
            "secret_access_key":{"value":Uuid::new_v4()},
        });
        let config = serde_json::from_value(settings.clone()).unwrap();
        let env = Some(serde_json::from_value(json!("test")).unwrap());
        settings["enabled"] = json!(true);
        Self {
            archive: Arc::new(
                S3LedgerArchive::from_config(&serde_json::from_value(settings).unwrap(), env)
                    .unwrap(),
            ),
            evidence: S3Bucket::versioned_evidence(&config, env).unwrap(),
            versions: S3Bucket::ledger_versions(&config, env).unwrap(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fault {
    Missing,
    MissingVersion,
    WrongVersion,
    Later,
    Changed,
    Drift,
    Corrupt,
    LostPut,
    RepeatToken,
    IncompleteListing,
    SwappedPrefix,
    HiddenCompletion,
}

type ManifestHook = Box<dyn FnMut(&str, bool) + Send>;
type ReadHook = Box<dyn Fn(&str) -> Option<Fault> + Send>;

#[derive(Default)]
struct State {
    files: BTreeMap<String, Vec<u8>>,
    fault: Option<(String, Fault)>,
    visits: usize,
    frozen: bool,
    during_read: Option<ReadHook>,
    manifest: Option<ManifestHook>,
    denied: usize,
}

pub(super) struct Bucket {
    pub port: u16,
    state: Arc<Mutex<State>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Bucket {
    /// One immutable local object. Only this endpoint accepts a CH manifest.
    pub fn checkpoint(body: Vec<u8>) -> Self {
        let bucket = Self::start();
        bucket
            .state
            .lock()
            .unwrap()
            .files
            .insert(CHECKPOINT.into(), body);
        bucket
    }

    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State::default()));
        let server = state.clone();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut first = String::new();
                if reader.read_line(&mut first).unwrap() == 0 {
                    break;
                }
                let mut length = 0;
                let mut exclusive = false;
                let mut writer = None;
                for line in reader.by_ref().lines() {
                    let line = line.unwrap().to_ascii_lowercase();
                    if line.is_empty() {
                        break;
                    }
                    if line.starts_with("authorization:") {
                        assert!(
                            writer
                                .replace(line.contains("credential=fixture-writer/"))
                                .is_none()
                        );
                    }
                    if let Some(size) = line.strip_prefix("content-length:") {
                        length = size.trim().parse::<usize>().unwrap();
                    }
                    if let Some(value) = line.strip_prefix("if-none-match:") {
                        exclusive = value.trim() == "*";
                    }
                    if line == "expect: 100-continue" {
                        (&stream)
                            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                            .unwrap();
                    }
                }
                assert!(length < 128 * 1024);
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap();
                let target = parts.next().unwrap();
                if method == "PUT" {
                    assert!(exclusive);
                }
                let (code, extra, data) =
                    server
                        .lock()
                        .unwrap()
                        .handle(method, target, body, writer.unwrap());
                if code.is_empty() {
                    // Simulate a committed PUT whose response never arrived.
                    continue;
                }
                write!(
                    stream,
                    "HTTP/1.1 {code}\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n",
                    data.len()
                )
                .unwrap();
                stream.write_all(&data).unwrap();
            }
        });
        Self {
            port,
            state,
            thread: Some(thread),
        }
    }

    pub fn fault(&self, fault: Option<(String, Fault)>) {
        let mut state = self.state.lock().unwrap();
        state.fault = fault;
        state.visits = 0;
    }
    pub fn count(&self) -> usize {
        self.state.lock().unwrap().files.len()
    }
    pub fn visits(&self) -> usize {
        self.state.lock().unwrap().visits
    }
    pub fn watch_manifests(&self, hook: impl FnMut(&str, bool) + Send + 'static) {
        let mut state = self.state.lock().unwrap();
        assert!(!state.frozen);
        state.manifest = Some(Box::new(hook));
    }
    pub fn on_pinned_read(&self, hook: impl Fn(&str) -> Option<Fault> + Send + 'static) {
        let mut state = self.state.lock().unwrap();
        assert!(state.frozen);
        state.during_read = Some(Box::new(hook));
    }
    pub fn freeze(&self) {
        let mut state = self.state.lock().unwrap();
        assert!(state.fault.is_none());
        state.frozen = true;
    }
}

impl Drop for Bucket {
    fn drop(&mut self) {
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        let result = self.thread.take().unwrap().join();
        if !std::thread::panicking() {
            result.unwrap();
            assert_eq!(self.state.lock().unwrap().denied, 0);
        }
    }
}

type Reply = (&'static str, &'static str, Vec<u8>);
const XML: &str = "Content-Type: application/xml\r\n";
const VERSION: &str = "x-amz-version-id: first\r\nLast-Modified: Thu, 01 Jan 2026 02:00:00 GMT\r\n";

fn absent() -> Reply {
    (
        "404 Not Found",
        XML,
        b"<Error><Code>NoSuchKey</Code></Error>".to_vec(),
    )
}

const CHECKPOINT: &str = "manifests/ch/checkpoint-test.done.json";

impl State {
    fn handle(&mut self, method: &str, target: &str, body: Vec<u8>, writer: bool) -> Reply {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let prefix = query
            .split('&')
            .find_map(|p| p.strip_prefix("prefix="))
            .map(|k| k.replace("%2F", "/").replace("%2f", "/"));
        let list = query.contains("list-type=2");
        if self.frozen && (list || method != "GET") {
            self.denied += 1;
            return absent();
        }
        let key = prefix
            .as_deref()
            .unwrap_or_else(|| path.strip_prefix("/restore/").unwrap());
        if self.files.contains_key(CHECKPOINT) {
            assert_eq!(key, CHECKPOINT);
            assert!(!writer && method == "GET");
        } else {
            assert!(key.starts_with("ledger/") || key.starts_with("manifests/ledger/"));
        }
        // Test the credential boundary independently of the child process.
        // The archive writer cannot inspect or modify backup manifests.
        if writer {
            assert!(key.starts_with("ledger/"));
        }
        if method == "PUT" {
            assert_eq!(writer, key.starts_with("ledger/"));
        }
        let fault = self
            .fault
            .as_ref()
            .and_then(|(k, f)| (k == key).then_some(*f));
        if fault.is_some() {
            self.visits += 1;
        }
        if method == "PUT" {
            if self.files.contains_key(key) {
                return (
                    "412 Precondition Failed",
                    XML,
                    b"<Error><Code>PreconditionFailed</Code></Error>".to_vec(),
                );
            }
            assert!(!body.is_empty());
            self.files.insert(key.to_owned(), body);
            if !writer && let Some(hook) = &mut self.manifest {
                hook(key, true);
            }
            if fault == Some(Fault::LostPut) {
                return ("", "", Vec::new());
            }
            return ("200 OK", VERSION, vec![]);
        }
        assert_eq!(method, "GET");
        if list {
            return self.page(key, query, fault);
        }
        let stored = self
            .files
            .get(key)
            .filter(|_| fault != Some(Fault::Missing));
        if query.contains("versions") {
            if !writer && let Some(hook) = &mut self.manifest {
                hook(key, false);
            }
            let entry=stored.map(|v|format!("<Version><Key>{key}</Key><VersionId>first</VersionId><IsLatest>true</IsLatest><LastModified>2026-01-01T02:00:00Z</LastModified><Size>{}</Size></Version>",v.len())).unwrap_or_default();
            let xml = format!(
                "<ListVersionsResult><Name>restore</Name><Prefix>{key}</Prefix><IsTruncated>false</IsTruncated>{entry}</ListVersionsResult>"
            );
            return ("200 OK", XML, xml.into_bytes());
        }
        let Some(mut data) = stored.cloned() else {
            return absent();
        };
        let pinned = query.contains("versionId=first");
        if query.contains("versionId=") && !pinned {
            return absent();
        }
        let fault = if pinned && key.starts_with("ledger/") {
            self.during_read
                .as_ref()
                .and_then(|hook| hook(key))
                .or(fault)
        } else {
            fault
        };
        if fault == Some(Fault::MissingVersion) && pinned {
            return absent();
        }
        if (fault == Some(Fault::WrongVersion) && pinned)
            || (fault == Some(Fault::Later) && !pinned)
        {
            return (
                "200 OK",
                "x-amz-version-id: other\r\nLast-Modified: Thu, 01 Jan 2026 02:00:00 GMT\r\n",
                data,
            );
        }
        if fault == Some(Fault::Corrupt)
            || (!pinned
                && (fault == Some(Fault::Changed)
                    || (fault == Some(Fault::Drift) && self.visits > 3)))
        {
            data[0] ^= 1;
        }
        ("200 OK", VERSION, data)
    }
}

impl State {
    fn page(&self, key: &str, query: &str, fault: Option<Fault>) -> Reply {
        let token = query
            .split('&')
            .find_map(|p| p.strip_prefix("continuation-token="));
        let offset = token
            .map(|s| s.strip_prefix("part-").unwrap().parse::<usize>().unwrap())
            .unwrap_or_default();
        let limit = if key == "ledger/" { 5 } else { 1 };
        let all: Vec<_> = self
            .files
            .keys()
            .filter(|k| {
                k.starts_with(key)
                    && !(fault == Some(Fault::HiddenCompletion) && k.ends_with(".done.json"))
            })
            .collect();
        let end = all.len().min(offset + limit);
        let entries: String = all[offset..end]
            .iter()
            .map(|k| if key==CHECKPOINT {
                format!("<Contents><Key>{k}</Key><LastModified>2026-12-10T00:00:00Z</LastModified></Contents>")
            } else {format!("<Contents><Key>{k}</Key></Contents>")})
            .collect();
        let current = token
            .map(|t| format!("<ContinuationToken>{t}</ContinuationToken>"))
            .unwrap_or_default();
        let mut more = end < all.len();
        let mut next = end;
        let mut prefix = key;
        let mut last_omitted = false;
        if offset > 0 {
            match fault {
                Some(Fault::RepeatToken) => {
                    more = true;
                    next = offset;
                }
                Some(Fault::IncompleteListing) => {
                    more = false;
                    last_omitted = true;
                }
                Some(Fault::SwappedPrefix) => prefix = "ledger/other/",
                _ => {}
            }
        }
        let marker = if last_omitted {
            String::new()
        } else {
            format!("<IsTruncated>{more}</IsTruncated>")
        };
        let following = if more {
            format!("<NextContinuationToken>part-{next}</NextContinuationToken>")
        } else {
            String::new()
        };
        let count = end - offset;
        let xml = format!(
            "<ListBucketResult><Name>restore</Name><Prefix>{prefix}</Prefix><KeyCount>{count}</KeyCount>{marker}{current}{following}{entries}</ListBucketResult>"
        );
        ("200 OK", XML, xml.into_bytes())
    }
}

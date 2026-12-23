//! Read-only loopback endpoints for the two object stores used by checks 4 and 5.
use super::*;
use metrilark_storage::lifecycle_copy::RegistryEntry;
use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::thread::JoinHandle;

const MAINT: &str = "/run/secrets/restore-maint";
const JOURNAL: &str = "/run/secrets/verify-maint";
const ACCESS: &str = "/run/secrets/verify-access";
const KEY: &str = "/run/secrets/verify-key";
pub(super) const FILES: [&str; 4] = [MAINT, JOURNAL, ACCESS, KEY];

pub(super) async fn prepare(db: &PgPool) -> RegistryEntry {
    let entry = RegistryEntry {
        registry_seq: 1,
        id: id(96),
        kind: "project".into(),
        organization_id: Some(id(97)),
        project_id: Some(id(98)),
        user_id: None,
        up_to_generation: Some(1),
        key_name: None,
        fenced_at: fixture_day().and_hms_opt(0, 0, 0).unwrap().and_utc(),
    };
    assert!(
        crate::pg_rows::registry_entry_exists(db, &entry).await,
        "original registry row must survive the entire restore"
    );
    for path in [ACCESS, KEY] {
        install(path, &Uuid::new_v4().simple().to_string());
    }
    entry
}

pub(super) struct Stores {
    port: u16,
    task: Option<JoinHandle<Vec<String>>>,
}

impl Stores {
    pub(super) fn start(child: &mut Operator, case: &str, mut entry: RegistryEntry) -> Self {
        if case == "damage" {
            entry.registry_seq = 2;
            entry.id = id(100);
            entry.project_id = Some(id(101));
        }
        let invalid = case == "invalid";
        let missing = case == "dimensions";
        let leftover = case == "damage";
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = std::thread::spawn(move || {
            let mut visits = Vec::new();
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut first = String::new();
                if reader.read_line(&mut first).unwrap() == 0 {
                    break;
                }
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let mut request = first.split_whitespace();
                assert_eq!(request.next(), Some("GET"));
                let target = request.next().unwrap();
                let (path, query) = target.split_once('?').unwrap_or((target, ""));
                let (status, body) = if path.trim_end_matches('/') == "/exports-copy"
                    && query.contains("versioning")
                {
                    visits.push("versioning".into());
                    if invalid {
                        ("200 OK",b"<VersioningConfiguration><Status>Suspended</Status></VersioningConfiguration>".to_vec())
                    } else {
                        ("200 OK", b"<VersioningConfiguration/>".to_vec())
                    }
                } else if path == format!("/registry-copy/{}", entry.key()) {
                    visits.push("get".to_string());
                    if missing {
                        (
                            "404 Not Found",
                            b"<Error><Code>NoSuchKey</Code></Error>".to_vec(),
                        )
                    } else {
                        let mut body = entry.clone();
                        if invalid {
                            body.registry_seq += 1;
                        }
                        ("200 OK", body.body())
                    }
                } else {
                    let prefix = query
                        .split('&')
                        .find_map(|s| s.strip_prefix("prefix="))
                        .unwrap()
                        .replace("%2F", "/");
                    let export = format!("exports/{}/{}/", id(97), id(98));
                    let key = match (path.trim_end_matches('/'), prefix.as_str()) {
                        ("/registry-copy", "registry/") => Some(entry.key()),
                        ("/registry-copy", "lifecycle/" | "registry_void/") => None,
                        ("/exports-copy", p) if p == export => {
                            leftover.then(|| format!("{export}{}.age", id(99)))
                        }
                        _ => panic!("unexpected object list"),
                    };
                    visits.push(if prefix == export {
                        "exports/".to_owned()
                    } else {
                        prefix
                    });
                    let contents=key.map(|key|format!("<Contents><Key>{key}</Key><Size>1</Size><LastModified>2026-01-10T00:00:00Z</LastModified></Contents>")).unwrap_or_default();
                    ("200 OK",format!("<ListBucketResult><IsTruncated>false</IsTruncated>{contents}</ListBucketResult>").into_bytes())
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
            visits
        });
        child
            .env("METRILARK__CLICKHOUSE_MAINT__DATABASE", database())
            .env("METRILARK__CLICKHOUSE_MAINT__PASSWORD_FILE", MAINT)
            .env("METRILARK__JOURNAL_MAINT_DB__PORT", "5444")
            .env(
                "METRILARK__JOURNAL_MAINT_DB__DATABASE",
                env::var("METRILARK_TEST_STEP9_DATABASE").unwrap(),
            )
            .env("METRILARK__JOURNAL_MAINT_DB__PASSWORD_FILE", JOURNAL);
        for (section, bucket) in [
            ("LIFECYCLE_COPY", "registry-copy"),
            ("EXPORTS", "exports-copy"),
        ] {
            let prefix = format!("METRILARK__{section}__");
            child
                .env(
                    format!("{prefix}ENDPOINT"),
                    format!("http://127.0.0.1:{port}"),
                )
                .env(format!("{prefix}BUCKET"), bucket)
                .env(format!("{prefix}REGION"), "us-east-1")
                .env(format!("{prefix}ACCESS_KEY_ID__FILE"), ACCESS)
                .env(format!("{prefix}SECRET_ACCESS_KEY__FILE"), KEY);
        }
        Self {
            port,
            task: Some(task),
        }
    }

    pub(super) fn check(mut self, checks: &[Value], case: &str) {
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        let visits = self.task.take().unwrap().join().unwrap();
        let rows = &checks[3];
        let seq = &checks[4];
        if case == "invalid" {
            assert_eq!(rows["outcome"], "unavailable", "{rows}");
            assert_eq!(rows["code"], "export_store_bucket_versioned");
            assert_eq!(seq["outcome"], "unavailable", "{seq}");
            assert_eq!(seq["code"], "registry_copy_incomplete");
            assert_eq!(
                visits,
                [
                    "versioning",
                    "registry/",
                    "get",
                    "lifecycle/",
                    "registry_void/"
                ]
            );
            return;
        }
        assert_eq!(rows["details"]["counted"], 3, "{rows}");
        assert_eq!(rows["details"]["skipped"], json!([]));
        if case == "damage" {
            assert_eq!(rows["code"], "registry_rows_remain");
            let remaining = rows["details"]["remaining"].as_array().unwrap();
            assert_eq!(remaining.len(), 3, "{rows}");
            for store in ["clickhouse", "journal", "exports"] {
                assert!(remaining.contains(
                    &json!({"entry":{"kind":"project","id":id(98)},"store":store,"rows":1})
                ));
            }
        } else {
            assert_eq!(rows["outcome"], "passed");
        }
        if case == "dimensions" {
            assert_eq!(seq["outcome"], "unavailable", "{seq}");
            assert_eq!(seq["code"], "lifecycle_copy_rejected");
            assert_eq!(visits, ["versioning", "exports/", "registry/", "get"]);
        } else {
            assert_eq!(seq["details"]["control_plane"], 1, "{seq}");
            if case == "damage" {
                assert_eq!(seq["code"], "registry_seq_behind_copy", "{seq}");
                assert_eq!(seq["details"]["copy"], 2);
            } else {
                assert_eq!(seq["outcome"], "passed", "{seq}");
                assert_eq!(seq["details"]["copy"], 1);
            }
            assert_eq!(
                visits,
                [
                    "versioning",
                    "exports/",
                    "registry/",
                    "get",
                    "lifecycle/",
                    "registry_void/"
                ]
            );
        }
    }
}

impl Drop for Stores {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            let _ = TcpStream::connect(("127.0.0.1", self.port));
            let _ = task.join();
        }
    }
}

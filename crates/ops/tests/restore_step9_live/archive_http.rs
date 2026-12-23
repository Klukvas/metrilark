//! Local read-only versioned object fixture. Requests go through the
//! ordinary S3 client. Only the test controls which response is lost.
use super::*;
#[path = "archive_barrier.rs"]
mod barrier;
#[path = "archive_copy.rs"]
mod copy;
pub(super) use copy::{History, history, reopen, selected};
use metrilark_metering::archive::done_key;
use metrilark_storage::ledger_archive::S3LedgerArchive;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    None,
    Missing,
    Changed,
    History,
    Manifest,
    AbsentDay(NaiveDate),
    MissingCopy,
    ChangedCopy,
    LostVersion,
    WrongVersion,
}

pub struct Archive {
    pub store: S3LedgerArchive,
    address: SocketAddr,
    barrier: Arc<barrier::Barrier>,
    fault: Arc<Mutex<Fault>>,
    join: Option<thread::JoinHandle<()>>,
}

impl Archive {
    pub fn start(day: NaiveDate) -> Self {
        Self::days(vec![day])
    }

    pub fn bound(day: NaiveDate, request: &metrilark_metering::HourlyEvidenceRequest) -> Self {
        Self::listen(vec![day], Some(history(request, &[day]).0))
    }

    pub fn port(&self) -> u16 {
        self.address.port()
    }

    pub fn days(days: Vec<NaiveDate>) -> Self {
        Self::listen(days, None)
    }

    fn listen(days: Vec<NaiveDate>, evidence: Option<copy::History>) -> Self {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = socket.local_addr().unwrap();
        let settings = serde_json::from_value(json!({
            "enabled":true, "endpoint":format!("http://{address}"), "bucket":"restore",
            "region":"us-east-1", "access_key_id":{"value":Uuid::new_v4()},
            "secret_access_key":{"value":Uuid::new_v4()},
        }))
        .unwrap();
        let env = serde_json::from_value(json!("test")).unwrap();
        let store = S3LedgerArchive::from_config(&settings, Some(env)).unwrap();
        let fault = Arc::new(Mutex::new(Fault::None));
        let current = fault.clone();
        let barrier = Arc::new(barrier::Barrier::default());
        let held = barrier.clone();
        let join = thread::spawn(move || {
            for client in socket.incoming() {
                let mut client = client.unwrap();
                client
                    .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                    .unwrap();
                let mut lines = BufReader::new(&client).lines();
                let Some(line) = lines.next() else {
                    break;
                };
                let line = line.unwrap();
                for header in lines {
                    if header.unwrap().is_empty() {
                        break;
                    }
                }
                let target = line.split_whitespace().nth(1).unwrap();
                held.intercept(target);
                let fault = *current.lock().unwrap();
                let (code, extra, content) = evidence
                    .as_ref()
                    .and_then(|e| backup(e, target, fault))
                    .unwrap_or_else(|| reply(&days, target, fault));
                // The controlled cancellation test closes a pending GET.
                let _ = write!(
                    &mut client,
                    "HTTP/1.1 {code}\r\nConnection: close\r\nContent-Length: {}\r\n{extra}\r\n{content}",
                    content.len()
                );
            }
        });
        Self {
            store,
            address,
            barrier,
            fault,
            join: Some(join),
        }
    }

    pub fn change(&self, fault: Fault) {
        *self.fault.lock().unwrap() = fault;
    }
}

impl Drop for Archive {
    fn drop(&mut self) {
        drop(TcpStream::connect(self.address));
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn backup(
    evidence: &copy::History,
    target: &str,
    fault: Fault,
) -> Option<(&'static str, &'static str, String)> {
    for (key, bytes) in &evidence.0 {
        if target.contains("versions") && target.contains(key.rsplit('/').next().unwrap()) {
            if fault == Fault::MissingCopy {
                return None;
            }
            let xml = format!(
                "<ListVersionsResult><Name>restore</Name><Prefix>{key}</Prefix>\
                <IsTruncated>false</IsTruncated><Version><Key>{key}</Key><VersionId>first</VersionId>\
                <IsLatest>true</IsLatest><LastModified>2026-01-01T02:00:00Z</LastModified>\
                <Size>{}</Size></Version></ListVersionsResult>",
                bytes.len()
            );
            return Some(("200 OK", "Content-Type: application/xml\r\n", xml));
        }
        if target.split('?').next() == Some(&format!("/restore/{key}")) {
            let mut body = String::from_utf8(bytes.clone()).unwrap();
            if fault == Fault::ChangedCopy && !target.contains("versionId=first") {
                body.push(' ');
            }
            return Some((
                "200 OK",
                "x-amz-version-id: first\r\nLast-Modified: Thu, 01 Jan 2026 02:00:00 GMT\r\n",
                body,
            ));
        }
    }
    None
}

fn reply(days: &[NaiveDate], target: &str, fault: Fault) -> (&'static str, &'static str, String) {
    let absent = || {
        (
            "404 Not Found",
            "",
            "<Error><Code>NoSuchKey</Code></Error>".to_string(),
        )
    };
    let Some(&day) = days.iter().find(|day| target.contains(&day.to_string())) else {
        return absent();
    };
    if fault == Fault::AbsentDay(day) {
        return absent();
    }
    let key = done_key(day);
    let path = target.split('?').next().unwrap();
    let object = json!({
        "format": ARCHIVE_FORMAT, "day":day, "adjustments":[],
        "usage":[{
            "organization_id":id(7), "environment_id":id(9), "env_kind":"production",
            "source_class":"public_browser", "bill_class":"billable", "tariff_rules_version":1,
            "hour_utc":day.and_hms_opt(23,0,0).unwrap().and_utc(), "units":5
        }],
    })
    .to_string();
    let done = json!({
        "format":ARCHIVE_FORMAT,"day":day,"object":object_key(day),
        "bytes":object.len(), "sha256":format!("{:x}", Sha256::digest(object.as_bytes())),
        "usage_rows":1, "adjustment_rows":0,
        "done_at":day.succ_opt().unwrap().and_hms_opt(2,0,0).unwrap().and_utc()
    })
    .to_string();
    let version = "x-amz-version-id: first\r\nLast-Modified: Thu, 01 Jan 2026 02:00:00 GMT\r\n";
    if target.contains("versions")
        && (target.contains(&format!("{day}.done.json")) || target.contains(&format!("{day}.json")))
    {
        let (key, size) = if target.contains(&format!("{day}.done.json")) {
            (key, done.len())
        } else {
            (object_key(day), object.len())
        };
        if fault == Fault::History {
            return absent();
        }
        let xml = format!(
            "<ListVersionsResult><Name>restore</Name><Prefix>{key}</Prefix>\
            <IsTruncated>false</IsTruncated><Version><Key>{key}</Key><VersionId>first</VersionId>\
            <IsLatest>true</IsLatest><LastModified>2026-01-01T02:00:00Z</LastModified>\
            <Size>{}</Size></Version></ListVersionsResult>",
            size
        );
        return ("200 OK", "Content-Type: application/xml\r\n", xml);
    }
    if path == format!("/restore/{key}") {
        if target.contains("versionId=first") {
            return ("200 OK", version, done);
        }
        if fault == Fault::Manifest {
            return (
                "200 OK",
                version,
                done.replace("\"usage_rows\":1", "\"usage_rows\":2"),
            );
        }
        return ("200 OK", version, done);
    }
    if path == format!("/restore/{}", object_key(day)) {
        return match fault {
            Fault::Missing => absent(),
            Fault::Changed => ("200 OK", "", object.replace("\"units\":5", "\"units\":6")),
            Fault::LostVersion if target.contains("versionId=first") => absent(),
            Fault::WrongVersion if target.contains("versionId=first") => {
                ("200 OK", "x-amz-version-id: other\r\n", object)
            }
            _ => ("200 OK", version, object),
        };
    }
    absent()
}

//! An active epoch change is a fatal runtime invariant violation.
//! Sticky writer refusal is covered at the deterministic engine-return seam.
use super::fixture::{Ingest, Scenario, Tenant, event_id, journal_admin, journal_payloads};
use super::http::Key;
use super::{event, send};
use sqlx::{PgPool, Row};
use std::io::{self, Write};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn readiness(ingest: &Ingest, expected_status: u16, expected_epoch: &str) {
    let (status, body) = metrilark_testkit::get(ingest.ops, "/readyz");
    assert_eq!(status, expected_status, "{body}");
    let report: serde_json::Value = serde_json::from_str(&body).expect("readiness JSON");
    assert_eq!(report["checks"]["journal_epoch"], expected_epoch, "{body}");
}

async fn restore(journal: &PgPool, epoch: i32, generation: i32, operation: Option<uuid::Uuid>) {
    sqlx::query("UPDATE journal.journal_meta SET epoch=$1, generation=$2, operation_id=$3")
        .bind(epoch)
        .bind(generation)
        .bind(operation)
        .execute(journal)
        .await
        .expect("restore original active epoch");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/ingest_real_path.py"]
async fn changed_epoch_stops_runtime_with_invariant_failure() {
    let _time = Scenario::new("changed_epoch_stops_runtime_with_invariant_failure");
    let journal = journal_admin().await;
    let meta = sqlx::query(
        "SELECT epoch, generation, operation_id FROM journal.journal_meta WHERE phase='active'",
    )
    .fetch_one(&journal)
    .await
    .expect("active meta");
    let epoch: i32 = meta.get("epoch");
    let generation: i32 = meta.get("generation");
    let operation: Option<uuid::Uuid> = meta.get("operation_id");
    let tenant = Tenant::new().await;
    let mut ingest =
        Ingest::configured(&[("METRILARK__INGEST__JOURNAL_EPOCH", &epoch.to_string())]).await;
    let accepted_id = event_id("epoch-pin");
    let accepted = send(
        &ingest,
        Key::Backend(&tenant.backend_secret),
        event(&accepted_id, "purchase"),
    )
    .await;
    assert_eq!(accepted.status, 202, "{}", accepted.body);
    assert_eq!(accepted.outcome(), "accepted");
    assert_eq!(journal_payloads(&journal, &accepted_id).await.len(), 1);
    readiness(&ingest, 200, "ok");

    let admin = journal.clone();
    // Join catches assertion panics; the shared fixture is restored before
    // resuming one, including failures during the actual epoch mutation.
    let outcome = tokio::spawn(async move {
        sqlx::query("UPDATE journal.journal_meta SET epoch=epoch+1, generation=generation+1, operation_id=$1")
            .bind(uuid::Uuid::new_v4()).execute(&admin).await.expect("change active epoch");
        let changed = Instant::now();
        let refused_id = event_id("epoch-refused");
        let body = event(&refused_id, "purchase").to_string();
        let refused = request(ingest.addr, "POST", "/v1/events", Some(&tenant.backend_secret), &body).await;
        // Restore before any further observation: a successful first refusal
        // must remain fatal even if the periodic read now sees the old epoch.
        restore(&admin, epoch, generation, operation).await;
        match refused {
            Ok(reply) => {
                assert_eq!(reply.status, 503, "{}", reply.body);
                let body: serde_json::Value = serde_json::from_str(&reply.body).expect("refusal JSON");
                assert_eq!(body["code"], "temporarily_unavailable");
                let retry_after = reply.head.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("retry-after").then(|| value.trim().parse::<u16>().expect("numeric Retry-After"))
                });
                assert!(retry_after.is_some_and(|seconds| seconds > 0), "{}", reply.head);
                check_probes(&ingest).await;
            }
            Err(error) => {
                // The writer latch itself is covered by pg_writer's unit test;
                // say so when this run could not observe it over HTTP.
                writeln!(std::io::stdout().lock(),
                    "real-path-epoch: writer latch not observed over HTTP, the epoch monitor stopped the process first",
                ).expect("write epoch runtime evidence");
                closed_transport(error)
            }
        }
        assert!(journal_payloads(&admin, &refused_id).await.is_empty());
        // A monitor may have stopped the process before any HTTP observation.
        // Only this exact fatal exit makes a transport close acceptable.
        let (status, stdout) = ingest.wait();
        assert_eq!(status.code(), Some(1), "runtime invariant failure: {stdout}");
        assert!(stdout.contains("\"code\":\"journal_epoch_mismatch\""), "{stdout}");
        assert!(stdout.contains("\"code\":\"service_failed\""), "{stdout}");
        writeln!(std::io::stdout().lock(),
            "real-path-epoch: process exit=1, journal_epoch_mismatch, service_failed, {:.3} ms after mutation",
            changed.elapsed().as_secs_f64() * 1000.0,
        ).expect("write epoch runtime evidence");
    }).await;
    restore(&journal, epoch, generation, operation).await;
    if let Err(error) = outcome {
        std::panic::resume_unwind(error.into_panic());
    }
}

struct Reply {
    status: u16,
    head: String,
    body: String,
}

/// Fallible only for transport: malformed HTTP and timed-out requests fail the
/// test rather than masquerading as a valid runtime shutdown.
async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    secret: Option<&str>,
    body: &str,
) -> io::Result<Reply> {
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut stream = TcpStream::connect(addr).await?;
        let authorization = secret.map(|secret| format!("Authorization: Bearer {secret}\r\n")).unwrap_or_default();
        let wire = format!("{method} {path} HTTP/1.1\r\nHost: ingest.test\r\nContent-Type: application/json\r\n{authorization}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        stream.write_all(wire.as_bytes()).await?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await?;
        if raw.is_empty() {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        let raw = String::from_utf8(raw).expect("HTTP UTF-8");
        // A process stopped mid-response leaves an incomplete head: a close.
        let Some((head, body)) = raw.split_once("\r\n\r\n") else {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        };
        let status = head.lines().next().and_then(|line| line.split(' ').nth(1))
            .and_then(|status| status.parse().ok()).expect("HTTP response status");
        let content_length = head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().expect("HTTP content length"))
        });
        if content_length.is_some_and(|length| body.len() < length) {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        Ok(Reply { status, head: head.to_owned(), body: body.to_owned() })
    }).await.expect("HTTP observation timed out instead of closing")
}

fn closed_transport(error: io::Error) {
    assert!(
        matches!(
            error.kind(),
            io::ErrorKind::ConnectionRefused
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::BrokenPipe
                | io::ErrorKind::UnexpectedEof
        ),
        "unexpected transport failure: {error}"
    );
}

async fn check_probes(ingest: &Ingest) {
    match request(ingest.ops, "GET", "/readyz", None, "").await {
        Ok(reply) => {
            assert_eq!(reply.status, 503, "{}", reply.body);
            let body: serde_json::Value =
                serde_json::from_str(&reply.body).expect("readiness JSON");
            assert_eq!(body["checks"]["journal_epoch"], "failed", "{body}");
        }
        Err(error) => closed_transport(error),
    }
    match request(ingest.ops, "GET", "/metrics", None, "").await {
        Ok(reply) => {
            assert_eq!(reply.status, 200, "{}", reply.body);
            let responses = reply
                .body
                .lines()
                .find(|line| {
                    [
                        "ingest_responses_total{",
                        "status=\"503\"",
                        "reason=\"authority_inconsistent\"",
                    ]
                    .iter()
                    .all(|part| line.contains(part))
                })
                .and_then(|line| line.rsplit(' ').next())
                .and_then(|value| value.parse::<f64>().ok());
            assert_eq!(responses, Some(1.0), "{}", reply.body);
        }
        Err(error) => closed_transport(error),
    }
}

//! The real client against local TCP servers that misbehave on purpose.
use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn client(port: u16) -> S3Copy {
    S3Copy::new(S3CopySettings {
        endpoint: format!("http://127.0.0.1:{port}"),
        bucket: "evidence".into(),
        region: "garage".into(),
        path_style: true,
        access_key_id: "GK0123456789abcdef01234567".into(),
        secret_access_key: "fixture-secret-not-real".into(),
    })
    .expect("client")
}

fn event() -> CopyEvent {
    CopyEvent {
        lifecycle_seq: 42,
        deletion_job_id: Some(Uuid::from_u128(7)),
        target_kind: "organization".into(),
        target_id: Uuid::from_u128(9),
        event: "cancelled".into(),
        at: chrono::DateTime::from_timestamp(1_800_000_000, 0).expect("time"),
    }
}

/// Reads one HTTP/1.1 request (headers and a Content-Length body).
async fn read_request(stream: &mut TcpStream) -> Option<()> {
    let mut seen = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let n = stream.read(&mut buffer).await.ok()?;
        if n == 0 {
            return None;
        }
        seen.extend_from_slice(&buffer[..n]);
        if let Some(end) = seen.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&seen[..end]).to_ascii_lowercase();
            if head.contains("expect: 100-continue") {
                stream
                    .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                    .await
                    .ok()?;
            }
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while seen.len() < end + 4 + length {
                let n = stream.read(&mut buffer).await.ok()?;
                if n == 0 {
                    return None;
                }
                seen.extend_from_slice(&buffer[..n]);
            }
            return Some(());
        }
    }
}

/// Answers each request with the next status of `script` (the last repeats).
async fn scripted(script: &'static [u16]) -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                if read_request(&mut stream).await.is_none() {
                    return;
                }
                let n = seen.fetch_add(1, Ordering::SeqCst);
                let code = script[n.min(script.len() - 1)];
                let reply = format!(
                    "HTTP/1.1 {code} X\r\nContent-Length: 0\r\nConnection: close\r\nETag: \"e\"\r\n\r\n"
                );
                let _ = stream.write_all(reply.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (port, count)
}

#[test]
fn key_and_body_carry_identifiers_only() {
    let event = event();
    assert_eq!(
        event.key(),
        format!("lifecycle/42-{}-cancelled.json", Uuid::from_u128(7))
    );
    let body: serde_json::Value = serde_json::from_slice(&event.body()).expect("json");
    let mut keys: Vec<_> = body.as_object().expect("object").keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        ["at", "deletion_job_id", "event", "lifecycle_seq", "target"]
    );
}

#[test]
fn statuses_map_to_stable_kinds() {
    assert_eq!(s3::status(403), CopyError::Auth);
    assert_eq!(s3::status(412), CopyError::Precondition);
    assert_eq!(s3::status(503), CopyError::Service);
    assert_eq!(s3::status(400), CopyError::Rejected);
    assert_eq!(
        CopyError::OutcomeUnknown.code(),
        "lifecycle_copy_outcome_unknown"
    );
}

#[test]
fn empty_keys_refuse_to_build() {
    let settings = S3CopySettings {
        endpoint: "http://127.0.0.1:1".into(),
        bucket: "evidence".into(),
        region: "garage".into(),
        path_style: true,
        access_key_id: "".into(),
        secret_access_key: "x".into(),
    };
    assert_eq!(S3Copy::new(settings).err(), Some(CopyError::Rejected));
    assert_eq!(format!("{:?}", client(1)), "S3Copy([REDACTED])");
}

#[tokio::test]
async fn ok_puts_once() {
    let (port, count) = scripted(&[200]).await;
    let e = event();
    client(port).put(&e.key(), e.body()).await.expect("put");
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn one_503_then_200_passes() {
    let (port, count) = scripted(&[503, 200]).await;
    let e = event();
    client(port)
        .put(&e.key(), e.body())
        .await
        .expect("put after retry");
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn permanent_503_stops_at_attempt_limit_within_budget() {
    let (port, count) = scripted(&[503]).await;
    let e = event();
    let copy = client(port);
    let started = Instant::now();
    let result = copy.put(&e.key(), e.body()).await;
    assert_eq!(result, Err(CopyError::Service));
    assert!(started.elapsed() <= PUT_BUDGET);
    assert_eq!(count.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn silent_server_fails_within_budget() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let e = event();
    // The budget bounds put, not the build: loading the TLS roots alone takes
    // about 250 ms and grows under a parallel nextest run.
    let copy = client(port);
    let started = Instant::now();
    let result = copy.put(&e.key(), e.body()).await;
    assert_eq!(result, Err(CopyError::OutcomeUnknown));
    assert!(started.elapsed() <= PUT_BUDGET + Duration::from_millis(300));
}

#[tokio::test]
async fn refused_connection_fails_fast() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    let e = event();
    let copy = client(port);
    let started = Instant::now();
    let result = copy.put(&e.key(), e.body()).await;
    assert!(result.is_err());
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn reset_connection_fails_fast() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            drop(stream);
        }
    });
    let e = event();
    let copy = client(port);
    let started = Instant::now();
    let result = copy.put(&e.key(), e.body()).await;
    assert!(result.is_err());
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn get_maps_a_free_key_to_none_and_refuses_other_prefixes() {
    let (port, count) = scripted(&[404, 403]).await;
    let copy = client(port);
    let key = event().key();
    assert_eq!(copy.get(&key).await, Ok(None));
    assert_eq!(copy.get(&key).await, Err(CopyError::Auth));
    assert_eq!(copy.get("ledger/1.json").await, Err(CopyError::Rejected));
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

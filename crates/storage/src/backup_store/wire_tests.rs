//! Exercise the real SDK's XML, request parameters, and response headers
//! over a loopback socket. No provider credentials or persistent bucket.
use super::*;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const KEY: &str = "manifests/pg/day.done.json";

fn listing(versions: &str) -> String {
    format!(
        "<ListVersionsResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Name>evidence</Name><Prefix>{KEY}</Prefix><IsTruncated>false</IsTruncated>{versions}</ListVersionsResult>"
    )
}

async fn serve(listener: TcpListener) {
    for step in 0..5 {
        let (socket, _) = listener.accept().await.expect("request");
        let mut reader = BufReader::new(socket);
        let mut request = String::new();
        reader.read_line(&mut request).await.expect("request line");
        let mut conditional = false;
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).await.expect("header") > 0);
            if line == "\r\n" {
                break;
            }
            conditional |= line.trim().eq_ignore_ascii_case("if-none-match: *");
            if line.trim().eq_ignore_ascii_case("expect: 100-continue") {
                reader
                    .get_mut()
                    .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                    .await
                    .expect("continue");
            }
        }
        let mut headers = "";
        let body = match step {
            0 | 2 => {
                assert!(
                    request.starts_with("GET /evidence")
                        && request.contains("versions")
                        && request.contains("prefix=")
                );
                if step == 0 {
                    listing("")
                } else {
                    listing(&format!(
                        "<Version><Key>{KEY}</Key><VersionId>later</VersionId><IsLatest>true</IsLatest><LastModified>2026-12-17T00:00:00Z</LastModified><Size>2</Size></Version>\
                         <Version><Key>{KEY}</Key><VersionId>first</VersionId><IsLatest>false</IsLatest><LastModified>2026-12-16T00:00:00Z</LastModified><Size>2</Size></Version>"
                    ))
                }
            }
            1 => {
                assert!(request.starts_with(&format!("PUT /evidence/{KEY}")) && conditional);
                let mut payload = [0; 2];
                reader.read_exact(&mut payload).await.expect("body");
                assert_eq!(&payload, b"{}");
                headers = "x-amz-version-id: first\r\n";
                String::new()
            }
            4 => {
                assert!(request.starts_with(&format!("GET /evidence/{KEY}")));
                assert!(!request.contains("versionId") && !request.contains("versions"));
                headers =
                    "x-amz-version-id: later\r\nLast-Modified: Thu, 17 Dec 2026 00:00:00 GMT\r\n";
                "[]".to_owned()
            }
            _ => {
                assert!(
                    request.starts_with(&format!("GET /evidence/{KEY}?"))
                        && request.contains("versionId=first")
                );
                headers =
                    "x-amz-version-id: first\r\nLast-Modified: Wed, 16 Dec 2026 00:00:00 GMT\r\n";
                "{}".to_owned()
            }
        };
        let response = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
            body.len()
        );
        reader
            .get_mut()
            .write_all(response.as_bytes())
            .await
            .expect("reply");
    }
}

#[tokio::test]
async fn first_put_and_subsequent_pinned_read_over_http() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let settings = LifecycleCopySettings {
        endpoint: format!("http://{}", listener.local_addr().expect("address")),
        region: "test".into(),
        ..Default::default()
    };
    let value = SecretString::from("fixture");
    let bucket = S3Bucket {
        client: client(&settings, &value, &value),
        bucket: "evidence".into(),
        scope: Some(MANIFEST_PREFIX),
        require_history: true,
    };
    let exercise = async {
        assert_eq!(bucket.get(KEY).await, Ok(None));
        bucket.put_new(KEY, b"{}".to_vec()).await.expect("put");
        assert_eq!(bucket.get(KEY).await, Ok(Some(b"{}".to_vec())));
        assert_eq!(bucket.current(KEY).await, Ok(Some(b"[]".to_vec())));
    };
    tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(serve(listener), exercise);
    })
    .await
    .expect("fixture timeout");
}

/// Answer every request on the listener with one fixed S3 error, so the SDK's
/// retries of a 5xx see the same thing.
async fn answer_with(listener: TcpListener, status: &str, code: &str) {
    let body = format!("<Error><Code>{code}</Code><Message>fixture</Message></Error>");
    let response = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/xml\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    loop {
        let (socket, _) = listener.accept().await.expect("request");
        let mut reader = BufReader::new(socket);
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.expect("header") == 0 || line == "\r\n" {
                break;
            }
        }
        reader
            .get_mut()
            .write_all(response.as_bytes())
            .await
            .expect("reply");
    }
}

fn probe_bucket(endpoint: String) -> S3Bucket {
    let settings = LifecycleCopySettings {
        endpoint,
        region: "test".into(),
        ..Default::default()
    };
    let value = SecretString::from("fixture");
    S3Bucket {
        client: client(&settings, &value, &value),
        bucket: "evidence".into(),
        scope: Some(MANIFEST_PREFIX),
        require_history: true,
    }
}

async fn probe_verdict(status: &str, code: &str) -> BucketError {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let bucket = probe_bucket(format!(
        "http://{}",
        listener.local_addr().expect("address")
    ));
    tokio::time::timeout(Duration::from_secs(20), async {
        tokio::select! {
            () = answer_with(listener, status, code) => unreachable!("fixture never ends"),
            verdict = bucket.versions_or_unknown(KEY) => verdict,
        }
    })
    .await
    .expect("fixture timeout")
}

#[tokio::test]
async fn the_s3_code_not_implemented_means_versions_unsupported() {
    assert_eq!(
        probe_verdict("501 Not Implemented", "NotImplemented").await,
        BucketError::VersionsUnsupported
    );
}

#[tokio::test]
async fn access_denied_fails_the_probe_with_its_own_error() {
    assert_eq!(
        probe_verdict("403 Forbidden", "AccessDenied").await,
        BucketError::Auth
    );
}

#[tokio::test]
async fn a_server_error_without_the_code_is_not_a_missing_feature() {
    // A bare 501 or a 500 names no S3 code: not "unsupported".
    assert_eq!(
        probe_verdict("501 Not Implemented", "InternalError").await,
        BucketError::OutcomeUnknown
    );
    assert_eq!(
        probe_verdict("500 Internal Server Error", "InternalError").await,
        BucketError::OutcomeUnknown
    );
}

#[tokio::test]
async fn a_transport_failure_fails_the_probe_with_its_own_error() {
    // A port nobody listens on: the connection is refused.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let endpoint = format!("http://{}", listener.local_addr().expect("address"));
    drop(listener);
    let verdict = tokio::time::timeout(
        Duration::from_secs(30),
        probe_bucket(endpoint).versions_or_unknown(KEY),
    )
    .await
    .expect("probe timeout");
    assert!(
        matches!(
            verdict,
            BucketError::Unreachable | BucketError::OutcomeUnknown
        ),
        "{verdict:?}"
    );
}

//! Exercise the real version-listing and pinned GET protocol on loopback.
use super::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const KEY: &str = "registry/one.json";
const MODIFIED: &str = "Mon, 01 Jan 2024 00:00:00 GMT";

fn page(id: &str, day: u8, latest: bool, more: bool) -> String {
    let next = if more {
        format!(
            "<NextKeyMarker>{KEY}</NextKeyMarker><NextVersionIdMarker>{id}</NextVersionIdMarker>"
        )
    } else {
        String::new()
    };
    format!(
        "<ListVersionsResult><Prefix>registry/</Prefix><IsTruncated>{more}</IsTruncated>{next}<Version><Key>{KEY}</Key><VersionId>{id}</VersionId><IsLatest>{latest}</IsLatest><Size>3</Size><LastModified>2024-01-{day:02}T00:00:00Z</LastModified></Version></ListVersionsResult>"
    )
}

async fn read(
    pages: Vec<String>,
    get: Option<(&str, &str, &str)>,
) -> Result<Vec<FirstObject>, CopyError> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = S3Copy::new(S3CopySettings {
        endpoint: format!("http://{}", listener.local_addr().unwrap()),
        bucket: "evidence".into(),
        region: "us-east-1".into(),
        path_style: true,
        access_key_id: "test-access".into(),
        secret_access_key: "test-secret".into(),
    })
    .unwrap();
    let serve = async {
        let replies = pages.iter().map(Some).chain(get.iter().map(|_| None));
        for (index, page) in replies.enumerate() {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut request = String::new();
            reader.read_line(&mut request).await.unwrap();
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).await.unwrap() == 0 || header == "\r\n" {
                    break;
                }
            }
            assert!(request.starts_with("GET "));
            let (extra, body) = if let Some(page) = page {
                assert!(
                    request.contains("versions") && request.contains("prefix=registry%2F"),
                    "{request}"
                );
                if index == 1 {
                    assert!(request.contains("key-marker=registry%2Fone.json"));
                    assert!(request.contains("version-id-marker=new"));
                }
                (String::new(), page.as_str())
            } else {
                assert!(
                    request.contains("/evidence/registry/one.json?")
                        && request.contains("versionId=old"),
                    "{request}"
                );
                let (version, date, data) = get.unwrap();
                (
                    format!("x-amz-version-id: {version}\r\nLast-Modified: {date}\r\n"),
                    data,
                )
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\n{extra}Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(client.read_first(HistoryPrefix::Registry), serve)
    })
    .await
    .unwrap();
    result
}

#[tokio::test]
async fn oldest_version_survives_page_boundary() {
    let rows = read(
        vec![page("new", 2, true, true), page("old", 1, false, false)],
        Some(("old", MODIFIED, "one")),
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, KEY);
    assert_eq!(rows[0].body, b"one");
    assert_eq!(rows[0].last_modified.timestamp(), 1_704_067_200);
}

#[tokio::test]
async fn rejects_changed_version_timestamp_or_size() {
    for reply in [
        ("new", MODIFIED, "two"),
        ("old", "Tue, 02 Jan 2024 00:00:00 GMT", "one"),
        ("old", MODIFIED, "xx"),
    ] {
        assert_eq!(
            read(vec![page("old", 1, true, false)], Some(reply)).await,
            Err(CopyError::Rejected)
        );
    }
}

#[tokio::test]
async fn refuses_incomplete_or_unversioned_history() {
    let base = page("old", 1, true, false);
    for xml in [
        page("null", 1, true, false),
        page("old", 1, false, false),
        base.replace(KEY, "lifecycle/other.json"),
        base.replace(
            "</ListVersionsResult>",
            "<DeleteMarker><Key>registry/one.json</Key></DeleteMarker></ListVersionsResult>",
        ),
        base.replace("<IsTruncated>false</IsTruncated>", ""),
        base.replace("<IsTruncated>false", "<IsTruncated>true"),
        base.replace("<Size>3", "<Size>999999"),
        base.replace("registry/", "registry_void/"),
    ] {
        assert_eq!(read(vec![xml], None).await, Err(CopyError::Rejected));
    }
    for next in [
        page("new", 1, false, true),
        page("old", 3, false, false),
        page("old", 1, true, false),
    ] {
        assert_eq!(
            read(vec![page("new", 2, true, true), next], None).await,
            Err(CopyError::Rejected)
        );
    }
}

fn configured(endpoint: &str) -> S3Copy {
    let copy: LifecycleCopySettings = serde_json::from_value(serde_json::json!({
        "endpoint":endpoint,"bucket":"evidence","region":"us-east-1",
        "access_key_id":{"value":"test-access"},"secret_access_key":{"value":"test-secret"}
    }))
    .unwrap();
    S3Copy::from_config(&copy, Some(DeployEnv::Test)).unwrap()
}

#[test]
fn configured_remote_requires_versions_even_during_tests() {
    assert!(configured("https://s3.example.org").require_history);
    assert!(configured("https://localhost").require_history);
    assert!(!configured("http://127.0.0.1:3900").require_history);
}

#[tokio::test]
async fn local_history_rejects_repeated_cursor() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = configured(&format!("http://{}", listener.local_addr().unwrap()));
    let serve = async {
        for retry in [false, true] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut request = String::new();
            reader.read_line(&mut request).await.unwrap();
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).await.unwrap() == 0 || header == "\r\n" {
                    break;
                }
            }
            assert!(request.contains("list-type=2"));
            assert_eq!(request.contains("continuation-token=repeat"), retry);
            let body = "<ListBucketResult><IsTruncated>true</IsTruncated><NextContinuationToken>repeat</NextContinuationToken></ListBucketResult>";
            let response = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(client.read_first(HistoryPrefix::Registry), serve)
    })
    .await
    .unwrap();
    assert_eq!(result, Err(CopyError::Rejected));
}

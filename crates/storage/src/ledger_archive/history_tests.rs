use super::*;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{DeleteMarkerEntry, ObjectVersion};

const KEY: &str = "ledger/2026-12-15.done.json";

fn version(id: &str, time: i64, latest: bool) -> ObjectVersion {
    ObjectVersion::builder()
        .key(KEY)
        .version_id(id)
        .last_modified(S3DateTime::from_secs(time))
        .is_latest(latest)
        .size(2)
        .build()
}

fn page(versions: Vec<ObjectVersion>) -> ListObjectVersionsOutput {
    ListObjectVersionsOutput::builder()
        .prefix(KEY)
        .is_truncated(false)
        .set_versions(Some(versions))
        .build()
}

#[test]
fn oldest_version_is_on_the_last_page() {
    let mut first = page(vec![version("new", 30, true), version("next", 20, false)]);
    first.is_truncated = Some(true);
    first.next_key_marker = Some(KEY.to_owned());
    first.next_version_id_marker = Some("next".into());
    let mut last = page(vec![version("old", 10, false)]);
    last.key_marker = first.next_key_marker.clone();
    last.version_id_marker = first.next_version_id_marker.clone();
    let mut history = History::default();
    assert_eq!(history.more(KEY, &first, DONE_LIMIT), Ok(true));
    assert_eq!(history.more(KEY, &last, DONE_LIMIT), Ok(false));
    assert_eq!(history.oldest.expect("first version").id, "old");

    for bad in [
        version("new", 10, false),
        version("old", 20, false),
        version("old", 10, true),
    ] {
        let mut history = History::default();
        assert_eq!(history.more(KEY, &first, DONE_LIMIT), Ok(true));
        last.versions = Some(vec![bad]);
        assert_eq!(
            history.more(KEY, &last, DONE_LIMIT),
            Err(StoreError::Rejected)
        );
    }
}

#[test]
fn incomplete_or_inconsistent_pagination_is_rejected() {
    let mut truncated = page(vec![version("v1", 1, true)]);
    truncated.is_truncated = Some(true);
    let mut missing = truncated.clone();
    missing.is_truncated = None;
    let mut wrong = truncated.clone();
    wrong.next_key_marker = Some(KEY.into());
    wrong.next_version_id_marker = Some("unknown".into());
    let mut stray = page(vec![version("v1", 1, true)]);
    stray.key_marker = Some(KEY.into());
    for bad in [truncated, missing, wrong, stray] {
        assert_eq!(
            History::default().more(KEY, &bad, DONE_LIMIT),
            Err(StoreError::Rejected)
        );
    }
}

#[test]
fn refuses_unversioned_deleted_or_ambiguous_evidence() {
    let item = version("id", 1, true);
    let mut deleted = page(vec![item.clone()]);
    deleted.delete_markers = Some(vec![DeleteMarkerEntry::builder().key(KEY).build()]);
    let mut other = item.clone();
    other.key = Some(format!("{KEY}.extra"));
    let mut unknown = item.clone();
    unknown.version_id = None;
    let mut oversized = item.clone();
    oversized.size = Some(DONE_LIMIT + 1);
    let mut undated = item.clone();
    undated.last_modified = None;
    for bad in [
        deleted,
        page(vec![other]),
        page(vec![unknown]),
        page(vec![oversized]),
        page(vec![undated]),
        page(vec![version("null", 1, true)]),
        page(vec![version("", 1, true)]),
        page(vec![version("id", 1, false)]),
        page(vec![item.clone(), version("old", 1, false)]),
        page(vec![item, version("old", 2, false)]),
    ] {
        assert_eq!(
            History::default().more(KEY, &bad, DONE_LIMIT),
            Err(StoreError::Rejected)
        );
    }
}

#[tokio::test]
async fn get_must_return_the_exact_listed_version_and_length() {
    let pinned = || Version {
        id: "old".into(),
        modified: S3DateTime::from_secs(10),
        size: 2,
    };
    let get = || {
        GetObjectOutput::builder()
            .body(ByteStream::from_static(b"{}"))
            .version_id("old")
            .last_modified(S3DateTime::from_secs(10))
            .content_length(2)
    };
    assert_eq!(pinned().read(get().build()).await, Ok(b"{}".to_vec()));
    for output in [
        get().version_id("new"),
        get().set_version_id(None),
        get().delete_marker(true),
        get().content_length(1),
        get().last_modified(S3DateTime::from_secs(20)),
        get().body(ByteStream::from_static(b"{")),
        get().body(ByteStream::from_static(b"{}!")),
    ] {
        assert_eq!(
            pinned().read(output.build()).await,
            Err(StoreError::Rejected)
        );
    }
}

#[test]
fn backup_and_ledger_manifests_use_their_own_budget() {
    let mut entry = version("first", 10, true);
    entry.size = Some(DONE_LIMIT + 1);
    let response = page(vec![entry]);
    assert_eq!(
        History::default().more(KEY, &response, DONE_LIMIT),
        Err(StoreError::Rejected)
    );
    assert_eq!(
        History::default().more(KEY, &response, 16 * 1024 * 1024),
        Ok(false)
    );
}

#[test]
fn first_write_requires_an_unambiguously_absent_key() {
    let empty = page(vec![]);
    let mut history = History::default();
    assert_eq!(history.more(KEY, &empty, DONE_LIMIT), Ok(false));
    assert!(history.oldest.is_none());
    let mut deleted = empty.clone();
    deleted.delete_markers = Some(vec![DeleteMarkerEntry::builder().key(KEY).build()]);
    let mut truncated = empty.clone();
    truncated.is_truncated = Some(true);
    let mut stray = empty.clone();
    stray.next_key_marker = Some(KEY.to_owned());
    let mut wrong = empty.clone();
    wrong.prefix = None;
    for bad in [deleted, truncated, stray, wrong] {
        assert_eq!(
            History::default().more(KEY, &bad, DONE_LIMIT),
            Err(StoreError::Rejected)
        );
    }
    let mut first = page(vec![version("new", 30, true)]);
    first.is_truncated = Some(true);
    first.next_key_marker = Some(KEY.to_owned());
    first.next_version_id_marker = Some("new".into());
    assert_eq!(history.more(KEY, &first, DONE_LIMIT), Ok(true));
    let mut continuation = empty;
    continuation.key_marker = first.next_key_marker;
    continuation.version_id_marker = first.next_version_id_marker;
    assert_eq!(
        history.more(KEY, &continuation, DONE_LIMIT),
        Err(StoreError::Rejected)
    );
}

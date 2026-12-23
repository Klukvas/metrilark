//! The export store against the `exports` bucket of the CI Garage
//! (scripts/dev/garage-init.sh). Registered via `scripts/ci.sh --only
//! integration`, which exports METRILARK_DEV_S3_* from the CI environment.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use metrilark_core::deploy::DeployEnv;
use metrilark_storage::export_store::{
    CHUNK_SIZE, ExportBody, ExportKey, ExportObjectKey, ExportObjects, ExportPrefix,
    ExportStoreError, S3ExportSettings, S3ExportStore, read_range,
};
use std::io::Write;
use uuid::Uuid;

fn store() -> S3ExportStore {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    S3ExportStore::new(S3ExportSettings {
        endpoint: format!("http://127.0.0.1:{}", var("METRILARK_DEV_S3_PORT")),
        bucket: "exports".into(),
        region: "garage".into(),
        path_style: true,
        access_key_id: var("METRILARK_DEV_S3_ACCESS_KEY_ID").into(),
        secret_access_key: var("METRILARK_DEV_S3_SECRET_KEY").into(),
        env: Some(DeployEnv::Test),
    })
    .expect("store")
}

fn encrypted(key: &ExportKey, plaintext: &[u8]) -> Vec<u8> {
    let mut writer = key.encrypt_into(Vec::new()).expect("writer");
    writer.write_all(plaintext).expect("write");
    writer.finish().expect("finish")
}

fn plaintext(length: u64) -> Vec<u8> {
    (0..length)
        .map(|i| u8::try_from((i * 17 + i / 3) % 241).expect("byte"))
        .collect()
}

#[tokio::test]
#[ignore = "needs the CI Garage (scripts/ci.sh --only integration)"]
async fn export_store_put_range_list_delete() {
    let store = store();
    let organization = Uuid::new_v4();
    let project = Uuid::new_v4();
    let neighbour = Uuid::new_v4();
    let key = ExportKey::generate();
    let plain = plaintext(3 * CHUNK_SIZE + 4321);
    let body = encrypted(&key, &plain);
    let size = body.len() as u64;
    let first = ExportObjectKey::new(organization, project, Uuid::new_v4());
    store
        .put(&first, ExportBody::Bytes(body.clone()))
        .await
        .expect("put bytes");

    // The export job uploads from a file on disk.
    let path = std::env::temp_dir().join(format!("metrilark-export-{}.age", Uuid::new_v4()));
    std::fs::write(&path, &body).expect("temp file");
    let second = ExportObjectKey::new(organization, project, Uuid::new_v4());
    let uploaded = store.put(&second, ExportBody::File(path.clone())).await;
    std::fs::remove_file(&path).expect("remove temp file");
    uploaded.expect("put file");
    let other = ExportObjectKey::new(organization, neighbour, Uuid::new_v4());
    store
        .put(&other, ExportBody::Bytes(body.clone()))
        .await
        .expect("put neighbour");

    let length = plain.len() as u64;
    for range in [
        0..100,
        CHUNK_SIZE - 3..CHUNK_SIZE + 3,
        2 * CHUNK_SIZE..length,
        0..length,
    ] {
        let start = usize::try_from(range.start).expect("start");
        let end = usize::try_from(range.end).expect("end");
        let read = read_range(&store, &second, size, length, &key, range.clone())
            .await
            .expect("range");
        assert_eq!(read, plain[start..end], "{range:?}");
    }
    assert_eq!(
        store.get_range(&first, 0..10).await.expect("raw head"),
        body[..10]
    );

    let prefix = ExportPrefix::project(organization, project);
    let mut listed = store.list(&prefix).await.expect("list");
    listed.sort_by(|a, b| a.key.cmp(&b.key));
    let mut expected = vec![first.as_str().to_owned(), second.as_str().to_owned()];
    expected.sort();
    assert_eq!(
        listed.iter().map(|o| o.key.clone()).collect::<Vec<_>>(),
        expected
    );
    assert!(listed.iter().all(|o| o.size == size));

    assert_eq!(store.delete_prefix(&prefix).await.expect("delete"), 2);
    assert!(store.list(&prefix).await.expect("list after").is_empty());
    assert_eq!(
        store.get_range(&first, 0..10).await,
        Err(ExportStoreError::NotFound)
    );
    let organization_prefix = ExportPrefix::organization(organization);
    let left = store.list(&organization_prefix).await.expect("neighbour");
    assert_eq!(left.len(), 1, "another project's export stays");
    store.delete(&other).await.expect("delete one");
    store.delete(&other).await.expect("deleting twice is fine");
    assert!(
        store
            .list(&organization_prefix)
            .await
            .expect("empty")
            .is_empty()
    );
}

#[tokio::test]
#[ignore = "needs the CI Garage (scripts/ci.sh --only integration)"]
async fn bucket_has_no_versions() {
    store()
        .check_bucket()
        .await
        .expect("the exports bucket keeps no versions");
}

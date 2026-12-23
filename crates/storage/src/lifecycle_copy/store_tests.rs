//! Immutable writes against an in-memory store and the object formats.
use super::*;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A store that, like Garage, may ignore `If-None-Match` (`honours = false`).
#[derive(Debug, Default)]
struct Memory {
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
    honours: bool,
    /// The next put_new lands but answers 412, as a retried PUT may.
    landed_then_precondition: Mutex<bool>,
    puts: AtomicUsize,
}

impl LifecycleCopy for Memory {
    fn put<'a>(&'a self, key: &'a str, body: Vec<u8>) -> PutFuture<'a> {
        self.puts.fetch_add(1, Ordering::SeqCst);
        self.objects.lock().unwrap().insert(key.to_owned(), body);
        Box::pin(async { Ok(()) })
    }
}

impl CopyStore for Memory {
    fn put_new<'a>(&'a self, key: &'a str, body: Vec<u8>) -> PutFuture<'a> {
        self.puts.fetch_add(1, Ordering::SeqCst);
        let mut objects = self.objects.lock().unwrap();
        let landed = std::mem::take(&mut *self.landed_then_precondition.lock().unwrap());
        let result = if self.honours && objects.contains_key(key) {
            Err(CopyError::Precondition)
        } else {
            objects.insert(key.to_owned(), body);
            if landed {
                Err(CopyError::Precondition)
            } else {
                Ok(())
            }
        };
        Box::pin(async move { result })
    }
    fn get<'a>(&'a self, key: &'a str) -> GetFuture<'a> {
        let found = self.objects.lock().unwrap().get(key).cloned();
        Box::pin(async move { Ok(found) })
    }
    fn list(&self, prefix: CopyPrefix) -> ListFuture<'_> {
        let keys = self
            .objects
            .lock()
            .unwrap()
            .keys()
            .filter(|key| key.starts_with(prefix.as_str()))
            .cloned()
            .collect();
        Box::pin(async move { Ok(keys) })
    }
}

fn entry() -> RegistryEntry {
    RegistryEntry {
        registry_seq: 7,
        id: Uuid::from_u128(1),
        kind: "property_key".into(),
        organization_id: Some(Uuid::from_u128(2)),
        project_id: Some(Uuid::from_u128(3)),
        user_id: None,
        up_to_generation: None,
        key_name: Some("plan_tier".into()),
        fenced_at: chrono::DateTime::from_timestamp(1_800_000_000, 0).expect("time"),
    }
}

#[tokio::test]
async fn a_repeat_compares_bytes_and_writes_nothing() {
    let store = Memory::default();
    let key = entry().key();
    assert_eq!(
        write_once(&store, &key, entry().body()).await,
        Ok(Written::New)
    );
    assert_eq!(
        write_once(&store, &key, entry().body()).await,
        Ok(Written::Repeat)
    );
    assert_eq!(store.puts.load(Ordering::SeqCst), 1);
    assert_eq!(
        write_once(&store, &key, b"{}".to_vec()).await,
        Err(CopyError::Conflict)
    );
    assert_eq!(store.list(CopyPrefix::Registry).await, Ok(vec![key]));
}

#[tokio::test]
async fn a_precondition_is_settled_by_the_stored_bytes() {
    let store = Memory {
        honours: true,
        ..Memory::default()
    };
    *store.landed_then_precondition.lock().unwrap() = true;
    let key = entry().key();
    assert_eq!(
        write_once(&store, &key, entry().body()).await,
        Ok(Written::Repeat)
    );
}

#[tokio::test]
async fn only_the_two_prefixes_are_written() {
    let store = Memory::default();
    for key in ["ledger/1.json", "registry/", "../registry/1.json", "sops/x"] {
        assert_eq!(
            write_once(&store, key, b"{}".to_vec()).await,
            Err(CopyError::Rejected),
            "{key}"
        );
    }
    assert_eq!(store.puts.load(Ordering::SeqCst), 0);
}

#[test]
fn registry_object_carries_the_row_only() {
    let entry = entry();
    assert_eq!(
        entry.key(),
        format!("registry/7-property_key-{}.json", Uuid::from_u128(1))
    );
    let body: serde_json::Value = serde_json::from_slice(&entry.body()).expect("json");
    let mut keys: Vec<_> = body.as_object().expect("object").keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "fenced_at",
            "id",
            "key_name",
            "kind",
            "organization_id",
            "project_id",
            "registry_seq",
            "up_to_generation",
            "user_id"
        ]
    );
    assert_eq!(body["key_name"], "plan_tier");
    assert_eq!(body["user_id"], serde_json::Value::Null);
}

#[test]
fn an_event_without_a_job_keeps_the_key_shape() {
    let event = CopyEvent {
        lifecycle_seq: 9,
        deletion_job_id: None,
        target_kind: "user".into(),
        target_id: Uuid::from_u128(5),
        event: "deleted".into(),
        at: chrono::DateTime::from_timestamp(1_800_000_000, 0).expect("time"),
    };
    assert_eq!(
        event.key(),
        "lifecycle/9-00000000-0000-0000-0000-000000000000-deleted.json"
    );
    let body: serde_json::Value = serde_json::from_slice(&event.body()).expect("json");
    assert_eq!(body["deletion_job_id"], serde_json::Value::Null);
    assert_eq!(body["target"]["id"], Uuid::from_u128(5).to_string());
}

#[test]
fn lifecycle_keys_read_back_what_the_writer_wrote() {
    let job = uuid::Uuid::new_v4();
    let event = super::CopyEvent {
        lifecycle_seq: 42,
        deletion_job_id: Some(job),
        target_kind: "project".into(),
        target_id: uuid::Uuid::new_v4(),
        event: "cancelled".into(),
        at: chrono::DateTime::from_timestamp(1_800_000_000, 0).expect("time"),
    };
    let key = super::LifecycleKey::parse(&event.key()).expect("key");
    assert_eq!(key.key(), event.key());
    assert_eq!(
        (key.lifecycle_seq, key.deletion_job_id, key.event.as_str()),
        (42, job, "cancelled")
    );
    assert_eq!(super::event_at(&key, &event.body()), Some(event.at));
    let other = super::LifecycleKey {
        lifecycle_seq: 43,
        ..key.clone()
    };
    assert_eq!(
        super::event_at(&other, &event.body()),
        None,
        "a body under a foreign key"
    );
    for bad in [
        "registry/1-project-x.json",
        "lifecycle/0-00000000-0000-0000-0000-000000000000-scheduled.json",
        "lifecycle/1-not-a-uuid-scheduled.json",
        "lifecycle/1-00000000-0000-0000-0000-000000000000-renamed.json",
        "lifecycle/1-00000000-0000-0000-0000-000000000000-scheduled",
    ] {
        assert_eq!(super::LifecycleKey::parse(bad), None, "{bad}");
    }
}

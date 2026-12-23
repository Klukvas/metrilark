use super::*;
use crate::{
    fencing::fake::{Scratch, writer},
    host::tests::node,
    restore::core::{
        adjudication::Position,
        cut_file::{Body, test_header},
    },
};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;

struct Fixture {
    _scratch: Scratch,
    node: Node,
    dir: PathBuf,
    h: Header,
    bytes: Vec<u8>,
    m: Manifest,
}

impl Fixture {
    fn new() -> Self {
        let scratch = Scratch::new(&Uuid::new_v4().simple().to_string());
        let node = node(&scratch, "journal-a\n").unwrap();
        let h = test_header();
        let mut r = writer(Slot::A, h.volume.as_u128());
        r.generation = 1;
        r.dataset = h.dataset;
        r.activation = h.activation;
        r.assignment = None;
        r.operation = None;
        r.receipt_sha256 = hex(&h.bootstrap_sha256);
        node.store().lock().unwrap().replace(&r).unwrap();
        let (bytes, m) = Body::start(Vec::new(), &h)
            .unwrap()
            .append(
                Position {
                    txid: 100,
                    seq: 101,
                },
                h.partitions[0].lower,
            )
            .unwrap()
            .finish()
            .unwrap();
        let dir = node
            .state_dir
            .join("first-cuts")
            .join(h.operation.to_string());
        Self {
            _scratch: scratch,
            node,
            dir,
            h,
            bytes,
            m,
        }
    }
    fn put(&self) -> Result<Stored<'_>, HostError> {
        publish(&self.node, &self.h, self.m, self.bytes.as_slice())
    }
    fn read(&self) -> Result<Stored<'_>, HostError> {
        reopen(&self.node, &self.h, self.m)
    }
}

#[test]
fn stored_pair_survives_restart_and_exact_retries_preserve_both_inodes() {
    let f = Fixture::new();
    assert!(f.read().is_err());
    assert!(!f.dir.exists());
    assert!(hint(&f.node, f.h.operation).is_err());
    assert_eq!(f.put().unwrap().manifest(), f.m);
    assert_eq!(
        hint(&f.node, f.h.operation).unwrap(),
        (f.h.coverage, f.h.flush_lsn)
    );
    assert!(hint(&f.node, Uuid::new_v4()).is_err());
    let ids = || [BODY, RECEIPT].map(|file| fs::metadata(f.dir.join(file)).unwrap().ino());
    let saved = ids();
    assert_eq!(f.read().unwrap().manifest(), f.m);
    f.put().unwrap();
    let mut other = f.h.clone();
    other.flush_lsn += 1;
    let (b, m) = Body::start(Vec::new(), &other).unwrap().finish().unwrap();
    assert!(publish(&f.node, &other, m, b.as_slice()).is_err());
    assert!(publish(&f.node, &f.h, f.m, b.as_slice()).is_err());
    assert_eq!(ids(), saved);
    assert_eq!(fs::read(f.dir.join(BODY)).unwrap(), f.bytes);
}

#[test]
fn failures_before_rename_never_publish_and_an_abandoned_stage_is_preserved() {
    let f = Fixture::new();
    let mut corrupt = f.bytes.clone();
    corrupt[4] ^= 1;
    let mut extra = f.bytes.clone();
    extra.push(0);
    for stream in [&f.bytes[..f.bytes.len() - 1], &corrupt, &extra] {
        assert!(publish(&f.node, &f.h, f.m, stream).is_err());
        assert!(!f.dir.exists());
    }
    let partial = f.dir.with_file_name(format!(".{}.partial", f.h.operation));
    fs::create_dir(&partial).unwrap();
    assert!(f.put().is_err());
    assert!(partial.exists());
    assert!(!f.dir.exists());
    fs::remove_dir(partial).unwrap();
    f.put().unwrap();
}

#[test]
fn changed_or_missing_member_cannot_be_repaired_by_retry() {
    for name in [BODY, RECEIPT] {
        let f = Fixture::new();
        f.put().unwrap();
        let path = f.dir.join(name);
        let mut bytes = fs::read(&path).unwrap();
        bytes[4] ^= 1;
        fs::remove_file(&path).unwrap();
        assert!(f.read().is_err());
        assert!(f.put().is_err());
        assert!(!path.exists());
        fs::write(&path, &bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        assert!(f.read().is_err());
        assert!(f.put().is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn links_extra_files_loose_access_and_wrong_host_identity_are_not_authority() {
    let f = Fixture::new();
    f.put().unwrap();
    let path = f.dir.join(BODY);
    let extra = f.dir.join("unknown");
    fs::write(&extra, b"x").unwrap();
    assert!(f.read().is_err());
    fs::remove_file(extra).unwrap();
    let alias = f.node.state_dir.join("alias");
    fs::hard_link(&path, &alias).unwrap();
    assert!(f.read().is_err());
    fs::remove_file(&alias).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(f.read().is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    fs::rename(&path, &alias).unwrap();
    symlink(&alias, &path).unwrap();
    assert!(f.read().is_err());
    assert!(f.put().is_err());
    fs::remove_file(&path).unwrap();
    fs::rename(&alias, &path).unwrap();
    f.read().unwrap();
    let lock = f.node.store().lock().unwrap();
    assert!(f.read().is_err());
    let mut record = lock.read().unwrap().unwrap();
    record.receipt_sha256 = "ab".repeat(32);
    lock.replace(&record).unwrap();
    drop(lock);
    assert!(f.read().is_err());
}

#[test]
fn a_duplicate_descriptor_cannot_extend_the_completed_slot_change() {
    let f = Fixture::new();
    let first = f.node.changing_slot().unwrap();
    // A concurrent process launch can briefly retain this description
    // between fork and exec, even with CLOEXEC set.
    let duplicate = first.directory().try_clone().unwrap();
    assert!(f.node.changing_slot().is_err());
    drop(first);
    let second = f.node.changing_slot().unwrap();
    drop(duplicate);
    assert!(f.node.changing_slot().is_err());
    drop(second);
    f.put().unwrap();
}

#[test]
fn no_lock_handoff_or_publication_during_a_slot_change() {
    let f = Fixture::new();
    let guard = f.node.changing_slot().unwrap();
    assert!(f.put().is_err());
    drop(guard);
    f.node.set_marker(SESSION, Uuid::new_v4()).unwrap();
    assert!(f.put().is_err());
    f.node.clear_marker(SESSION).unwrap();
    f.put().unwrap();
}

#[test]
fn refuses_store_overflow_and_protects_the_emergency_reserve() {
    use directory::capacity;
    let gib = 1024u64.pow(3);
    let available = u128::from(2 * gib + 65536);
    assert!(capacity(gib - 100, 100, available + 100).is_ok());
    assert!(capacity(gib - 100, 101, available + 101).is_err());
    assert!(capacity(0, 100, available + 99).is_err());
    assert!(capacity(u64::MAX, 1, u128::MAX).is_err());
}

#[test]
fn losing_the_whole_object_cannot_reissue_the_same_operation() {
    let f = Fixture::new();
    f.put().unwrap();
    let lost = f.node.state_dir.join("offline");
    fs::rename(&f.dir, &lost).unwrap();
    assert!(f.read().is_err());
    assert!(f.put().is_err());
    let mut different = f.h.clone();
    different.flush_lsn += 1;
    let (other, receipt) = Body::start(Vec::new(), &different)
        .unwrap()
        .finish()
        .unwrap();
    assert!(publish(&f.node, &different, receipt, other.as_slice()).is_err());
    assert!(!f.dir.exists());
    fs::rename(lost, &f.dir).unwrap();
    f.read().unwrap();
    fs::remove_file(
        f.node
            .state_dir
            .join("first-cut-pins")
            .join(f.h.operation.to_string()),
    )
    .unwrap();
    assert!(f.read().is_err());
    assert!(f.put().is_err());
}

#[tokio::test]
async fn last_read_checks_both_files_and_retains_host_locks() {
    let f = Fixture::new();
    let proof = f.put().unwrap();
    let locked = proof.relock().await.unwrap();
    assert!(f.node.store().lock().is_err());
    assert!(f.node.changing_slot().is_err());
    drop(locked);
    for name in [BODY, RECEIPT] {
        let proof = f.read().unwrap();
        let original = f.dir.join(name);
        let lost = f.node.state_dir.join("unavailable");
        fs::rename(&original, &lost).unwrap();
        assert!(proof.relock().await.is_err());
        fs::rename(&lost, &original).unwrap();
    }
}

#[test]
fn the_ledger_receipt_names_one_body_and_exact_unchanged_cursor() {
    use metrilark_ingestion::budget_sampler::seed::{Origin, Position};
    let f = Fixture::new();
    let stored = f.put().unwrap();
    let mut cursor = Cursor {
        origin: Origin {
            dataset_id: f.h.dataset,
            activation_id: f.h.activation,
            epoch: 1,
        },
        position: Some(Position { txid: 90, seq: 90 }),
    };
    let receipt = stored.ledger_receipt(cursor).unwrap();
    assert_ne!(receipt.sha256, f.m.sha256());
    assert_eq!(receipt, f.read().unwrap().ledger_receipt(cursor).unwrap());
    cursor.position.as_mut().unwrap().seq -= 1;
    assert_ne!(receipt, stored.ledger_receipt(cursor).unwrap());
    cursor.position = None;
    assert!(stored.ledger_receipt(cursor).is_err());
    cursor.origin.epoch = 2;
    cursor.position = Some(Position { txid: 90, seq: 90 });
    assert!(stored.ledger_receipt(cursor).is_err());
}

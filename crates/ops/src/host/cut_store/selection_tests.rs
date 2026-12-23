#![allow(clippy::unwrap_used)]
use super::*;
use crate::{
    backup::{manifest::Store, plan::PlanPoint},
    fencing::fake::{Scratch, writer},
    host::{cut_store, tests::node},
    restore::core::{
        adjudication::Position,
        cut_file::{Body, Header, Manifest, test_header},
    },
};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;

struct Fixture {
    _scratch: Scratch,
    host: Node,
    header: Header,
    pin: LedgerPin,
    body: Vec<u8>,
    manifest: Manifest,
}
impl Fixture {
    fn new() -> Self {
        let scratch = Scratch::new(&Uuid::new_v4().simple().to_string());
        let host = node(&scratch, "journal-a\n").unwrap();
        let h = test_header();
        let mut r = writer(Slot::A, h.volume.as_u128());
        r.generation = 1;
        r.dataset = h.dataset;
        r.activation = h.activation;
        r.assignment = None;
        r.operation = None;
        r.receipt_sha256 = super::super::hex(&h.bootstrap_sha256);
        host.store().lock().unwrap().replace(&r).unwrap();
        let (body, manifest) = Body::start(Vec::new(), &h)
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
        let now = Utc::now();
        let point = PlanPoint {
            store: Store::Ledger,
            backup_id: "first".into(),
            started_at: now - chrono::Duration::minutes(1),
            finished_at: now,
            expires_at: now + Store::Ledger.lifetime(),
        };
        let day = now.date_naive().pred_opt().unwrap();
        let pin = LedgerPin {
            point,
            at: now,
            manifest_sha256: [7; 32],
            from: day,
            through: day,
        };
        Self {
            _scratch: scratch,
            host,
            header: h,
            pin,
            body,
            manifest,
        }
    }
    fn put(&self, pin: &LedgerPin) -> Result<(), HostError> {
        let id = self.header.operation;
        access(&self.host, id, |state, uid, host| {
            publish(state, uid, host, Record::new(host, id, pin.clone()))
        })
        .map(drop)
    }
    fn cut(&self) -> Result<Stored<'_>, HostError> {
        cut_store::publish(
            &self.host,
            &self.header,
            self.manifest,
            self.body.as_slice(),
        )
    }
    fn reread(&self) -> Result<Stored<'_>, HostError> {
        cut_store::reopen(&self.host, &self.header, self.manifest)
    }
    fn file(&self, which: &str) -> PathBuf {
        self.host
            .state_dir
            .join(which)
            .join(self.header.operation.to_string())
    }
}

#[test]
fn first_choice_is_immutable_and_bound_to_both_cut_receipts() {
    let f = Fixture::new();
    f.put(&f.pin).unwrap();
    let identity = || {
        [CHOICES, PINS].map(|key| {
            let file = f.file(key);
            let m = fs::metadata(&file).unwrap();
            assert_eq!(m.mode() & 0o7777, 0o400);
            (m.ino(), m.modified().unwrap(), fs::read(&file).unwrap())
        })
    };
    let before = identity();
    for case in 0..6 {
        let mut pin = f.pin.clone();
        match case {
            0 => pin.manifest_sha256[7] ^= 1,
            1 => pin.at += chrono::Duration::seconds(1),
            2 => pin.point.backup_id = "other".into(),
            3 => pin.from = pin.from.pred_opt().unwrap(),
            4 => pin.through = pin.through.succ_opt().unwrap(),
            _ => pin.point.expires_at += chrono::Duration::hours(1),
        }
        assert!(f.put(&pin).is_err());
    }
    let choice = f.cut().unwrap().choice.unwrap();
    f.put(&f.pin).unwrap();
    assert_eq!(identity(), before);
    assert_eq!(f.reread().unwrap().choice, Some(choice));
    for which in [PINS, CHOICES] {
        let file = f.file(which);
        let removed = file.with_extension("offline");
        fs::rename(&file, &removed).unwrap();
        assert!(f.reread().is_err());
        assert!(f.put(&f.pin).is_err());
        assert!(!file.exists());
        fs::rename(removed, file).unwrap();
    }
    assert_eq!(identity(), before);
    for which in [PINS, CHOICES] {
        fs::remove_file(f.file(which)).unwrap();
    }
    assert!(f.reread().is_err());
    assert!(f.put(&f.pin).is_err());
    assert!(f.cut().is_err());
}

#[test]
fn an_existing_standalone_cut_cannot_acquire_a_later_choice() {
    let f = Fixture::new();
    assert_eq!(f.cut().unwrap().choice, None);
    assert!(f.put(&f.pin).is_err());
    assert!(!f.file(CHOICES).exists());
    assert!(!f.file(PINS).exists());
    assert_eq!(f.reread().unwrap().choice, None);
}

#[test]
fn one_sided_nonprivate_and_replaced_files_never_issue_a_new_receipt() {
    for which in [CHOICES, PINS] {
        for case in 0..7 {
            let f = Fixture::new();
            f.put(&f.pin).unwrap();
            let file = f.file(which);
            let spare = f.host.state_dir.join("saved");
            let mut data = fs::read(&file).unwrap();
            match case {
                0 => fs::remove_file(&file).unwrap(),
                1 => fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap(),
                2 => {
                    fs::rename(&file, &spare).unwrap();
                    symlink(spare, &file).unwrap();
                }
                3 => fs::hard_link(&file, spare).unwrap(),
                _ => {
                    if case == 4 {
                        data.push(b' ');
                    } else if case == 5 {
                        data[0] ^= 1;
                    } else {
                        data.resize(4097, 0);
                    }
                    fs::remove_file(&file).unwrap();
                    fs::write(&file, data).unwrap();
                    fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
                }
            }
            assert!(f.put(&f.pin).is_err(), "{which} {case}");
            assert!(f.cut().is_err(), "{which} {case}");
        }
    }
}

#[test]
fn wrong_operation_and_stale_bootstrap_are_refused() {
    let f = Fixture::new();
    f.put(&f.pin).unwrap();
    let id = f.header.operation;
    let read_at = |id| {
        access(&f.host, id, |dir, uid, host| {
            read(dir, uid, host, id)?.ok_or_else(refused)
        })
    };
    assert!(read_at(id).is_ok());
    let other = Uuid::new_v4();
    for which in [CHOICES, PINS] {
        let file = f.file(which);
        fs::copy(&file, file.with_file_name(other.to_string())).unwrap();
    }
    assert!(read_at(other).is_err());
    let lock = f.host.store().lock().unwrap();
    let mut r = lock.read().unwrap().unwrap();
    r.receipt_sha256 = super::super::hex(&[41; 32]);
    lock.replace(&r).unwrap();
    drop(lock);
    assert!(read_at(id).is_err());
}

#[path = "selection_peer_tests.rs"]
mod pair;

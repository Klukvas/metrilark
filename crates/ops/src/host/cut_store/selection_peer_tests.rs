use super::*;
use crate::{
    host::{NodePaths, SlotOwners},
    restore::core::host_record::State,
};
use metrilark_ingestion::budget_sampler::seed::Origin;

struct Pair {
    f: Fixture,
    _tmp: Scratch,
    b: Node,
    registration: peer::Registration,
}

impl Pair {
    fn new() -> Self {
        let f = Fixture::new();
        let h = &f.header;
        let tmp = Scratch::new(&Uuid::new_v4().simple().to_string());
        let root = fs::metadata(&tmp.0).unwrap().uid();
        let paths = NodePaths {
            profiles: tmp.0.join("profiles"),
            journal_root: tmp.0.join("journal"),
            state_root: tmp.0.join("state"),
            root,
            slot_owners: SlotOwners {
                slot_a: root,
                slot_b: root,
            },
        };
        fs::write(&paths.profiles, b"journal-b\n").unwrap();
        fs::set_permissions(&paths.profiles, fs::Permissions::from_mode(0o600)).unwrap();
        fs::create_dir_all(paths.journal_root.join("slot_b")).unwrap();
        for dir in [paths.state_root.clone(), paths.state_root.join("slot_b")] {
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let b = Node::load(&paths).unwrap();
        let candidate = (Uuid::new_v4(), Uuid::new_v4());
        let host = HostRecord {
            slot: Slot::B,
            volume_incarnation: candidate.0,
            state: State::Eligible,
            assignment: Some(candidate.1),
            registered_lsn: Some("0/8".into()),
            ..f.host.record().unwrap().unwrap()
        };
        b.store().lock().unwrap().replace(&host).unwrap();
        let registration = peer::Registration {
            origin: Origin {
                dataset_id: h.dataset,
                activation_id: h.activation,
                epoch: 1,
            },
            primary: h.volume,
            candidate,
            source: h.source_sha256,
            flush: h.flush_lsn,
        };
        Self {
            f,
            _tmp: tmp,
            b,
            registration,
        }
    }
    fn save(&self) -> Result<(), HostError> {
        self.registration.save(
            &self.f.host,
            &self.b,
            self.f.header.operation,
            self.f.pin.clone(),
            || Ok(()),
        )
    }
    fn read(&self) -> Result<Record, HostError> {
        peer::original(&self.f.host, Some(&self.b), self.f.header.operation)
    }
    fn files(&self) -> [[PathBuf; 2]; 2] {
        [&self.f.host, &self.b].map(|n| {
            [CHOICES, PINS].map(|key| {
                n.state_dir
                    .join(key)
                    .join(self.f.header.operation.to_string())
            })
        })
    }
}

#[test]
fn either_missing_peer_or_half_is_a_permanent_refusal() {
    for side in 0..2 {
        for mask in 1..=3 {
            let p = Pair::new();
            p.save().unwrap();
            let files = p.files();
            for (i, path) in files[side].iter().enumerate() {
                if mask & (1 << i) != 0 {
                    fs::remove_file(path).unwrap();
                }
            }
            assert!(p.read().is_err());
            assert!(p.save().is_err());
            assert_eq!(standby_pin(&p.b, p.f.header.operation).is_ok(), side == 0);
            for (i, path) in files[side].iter().enumerate() {
                assert_eq!(path.try_exists().unwrap(), mask & (1 << i) == 0);
            }
        }
    }
}

#[test]
fn registration_or_slot_conflict_leaves_no_choice() {
    for which in 0..10 {
        let mut p = Pair::new();
        match which {
            0 => p.registration.origin.dataset_id = Uuid::new_v4(),
            1 => p.registration.origin.activation_id = Uuid::new_v4(),
            2 => p.registration.primary = Uuid::new_v4(),
            3 => p.registration.candidate.0 = p.registration.primary,
            4 => p.registration.candidate.1 = Uuid::new_v4(),
            5 => p.registration.flush = 7,
            6 => p.registration.source = [0; 32],
            7 => p.registration.origin.epoch = 2,
            8 => p.b.set_marker(SESSION, Uuid::new_v4()).unwrap(),
            _ => p.f.pin.point.expires_at = Utc::now(),
        }
        assert!(p.save().is_err(), "{which}");
        assert!(p.files().iter().flatten().all(|f| !f.try_exists().unwrap()));
    }
    let p = Pair::new();
    let lock = p.b.store().lock().unwrap();
    assert!(p.save().is_err());
    assert!(p.files().iter().flatten().all(|f| !f.try_exists().unwrap()));
    drop(lock);
    p.save().unwrap();
    let held = StandbyLock::take(&p.b).unwrap();
    assert!(p.b.store().lock().is_err());
    assert!(p.save().is_err());
    assert!(p.read().is_err());
    drop(held);
    p.save().unwrap();
}

#[test]
fn paired_evidence_never_downgrades_or_retargets_a_cut() {
    let mut p = Pair::new();
    let id = p.f.header.operation;
    p.save().unwrap();
    let digest = p.read().unwrap().digest().unwrap();
    assert!(peer::original(&p.f.host, None, id).is_err());
    assert!(standby_pin(&p.f.host, id).is_err());
    assert!(standby_pin(&p.b, Uuid::new_v4()).is_err());
    assert!(p.f.put(&p.f.pin).is_err());
    assert!(
        p.registration
            .save(&p.b, &p.f.host, id, p.f.pin.clone(), || Ok(()))
            .is_err()
    );
    p.registration.source[0] ^= 1;
    assert!(p.save().is_err());
    let state = p.f.host.changing_slot().unwrap();
    let lock = p.f.host.store().lock().unwrap();
    let bind = |h: &Header| binding(state.directory(), p.f.host.state_owner(), &lock, h);
    let mut wrong = p.f.header.clone();
    wrong.source_sha256 = p.registration.source;
    assert!(bind(&wrong).is_err());
    wrong = p.f.header.clone();
    wrong.flush_lsn = 7;
    assert!(bind(&wrong).is_err());
    assert_eq!(bind(&p.f.header).unwrap(), Some(digest));
    drop(lock);
    drop(state);
    assert_eq!(p.f.cut().unwrap().choice, Some(digest));
    let p = Pair::new();
    p.f.put(&p.f.pin).unwrap();
    assert!(p.save().is_err());
    assert!(p.read().is_err());
    assert!(!p.files()[1][0].exists());
    let p = Pair::new();
    p.f.cut().unwrap();
    assert!(p.save().is_err());
    assert!(p.files().iter().flatten().all(|f| !f.try_exists().unwrap()));
}

#[test]
fn a_consistent_but_different_standby_record_is_not_a_quorum() {
    let p = Pair::new();
    p.save().unwrap();
    let mut record = p.read().unwrap();
    let original = record.digest().unwrap();
    record.ledger.manifest_sha256[13] ^= 1;
    let [body, pin] = p.files()[1].clone();
    for (path, bytes) in [
        (body, record.bytes().unwrap()),
        (pin, record.digest().unwrap().to_vec()),
    ] {
        fs::remove_file(&path).unwrap();
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o400)).unwrap();
    }
    let id = p.f.header.operation;
    assert_eq!(standby_pin(&p.b, id).unwrap(), record.ledger);
    assert!(p.read().is_err());
    assert!(p.save().is_err());
    assert!(
        StandbyLock::take(&p.b)
            .unwrap()
            .check(id, original)
            .is_err()
    );
}

#[test]
fn loss_before_each_durable_create_stops_at_that_boundary() {
    for completed in 0..4 {
        let p = Pair::new();
        let mut checks = 0;
        let result = p.registration.save(
            &p.f.host,
            &p.b,
            p.f.header.operation,
            p.f.pin.clone(),
            || {
                checks += 1;
                if checks > completed {
                    Err(refused())
                } else {
                    Ok(())
                }
            },
        );
        assert!(result.is_err());
        assert_eq!(checks, completed + 1);
        let [[a, ap], [b, bp]] = p.files();
        let snapshot = || [&ap, &a, &bp, &b].map(|path| path.try_exists().unwrap());
        let present = std::array::from_fn(|i| i < completed);
        assert_eq!(snapshot(), present);
        assert!(p.read().is_err());
        if completed == 0 {
            p.save().unwrap();
        } else {
            assert!(p.save().is_err());
            assert_eq!(snapshot(), present);
        }
    }
}

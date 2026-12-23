#![allow(clippy::unwrap_used)]
use super::*;
use crate::host::cut_store::selection::{CHOICES, Directory, PINS};
use crate::{
    fencing::fake::{Scratch, writer},
    host::tests::node,
};
use std::io::Write;
use tokio::io::AsyncReadExt;

fn open() -> Open {
    Open {
        version: VERSION,
        environment: "test".into(),
        slot: "slot_a".into(),
        installation: Uuid::new_v4(),
        operation: Uuid::new_v4(),
        session: Uuid::new_v4(),
        mode: Mode::Retain,
    }
}

#[test]
fn the_installation_slot_and_operation_are_not_peer_choices() {
    let valid = open();
    let check = |msg: &Open| msg.check(Slot::A, valid.installation, valid.operation);
    check(&valid).unwrap();
    for change in 0..6 {
        let mut call: Open = serde_json::from_slice(&serde_json::to_vec(&valid).unwrap()).unwrap();
        match change {
            0 => call.version += 1,
            1 => call.environment = "production".into(),
            2 => call.installation = Uuid::new_v4(),
            3 => call.slot = "slot_b".into(),
            4 => call.operation = Uuid::new_v4(),
            _ => call.session = Uuid::nil(),
        }
        assert_eq!(check(&call), Err(CLOSED));
    }
}

#[test]
fn offers_cannot_be_substituted_between_nodes_or_new_sessions() {
    let mut call = open();
    let h = writer(Slot::A, 3);
    let mut offer = Offer {
        request: hash(&call).unwrap(),
        nonce: Uuid::new_v4(),
        host: String::from_utf8(h.encode()).unwrap(),
        existing: None,
    };
    assert_eq!(offer.check(&call).unwrap(), h);
    call.session = Uuid::new_v4();
    assert_eq!(offer.check(&call), Err(CLOSED));
    call.mode = Mode::Inspect;
    offer.request = hash(&call).unwrap();
    assert_eq!(offer.check(&call), Err(CLOSED));
    offer.existing = Some([0; 32]);
    assert_eq!(offer.check(&call), Err(CLOSED));
    offer.existing = Some([7; 32]);
    assert!(offer.check(&call).is_ok());
    call.slot = "slot_b".into();
    offer.request = hash(&call).unwrap();
    assert_eq!(offer.check(&call), Err(CLOSED));
}

#[test]
fn every_grant_requires_its_predecessor_and_the_same_selection() {
    let first = Grant {
        previous: [1; 32],
        nonce: Uuid::new_v4(),
        digest: [2; 32],
        phase: Phase::Reserve,
    };
    let check = |g: &Grant| g.check([1; 32], Phase::Reserve, Some([2; 32]));
    check(&first).unwrap();
    let reply = Reply {
        request: hash(&first).unwrap(),
        nonce: Uuid::new_v4(),
    };
    let binding = reply.check(&first).unwrap();
    assert_ne!(binding, first.previous);
    for changed in [
        Grant {
            previous: binding,
            ..first
        },
        Grant {
            phase: Phase::Publish,
            ..first
        },
        Grant {
            digest: [3; 32],
            ..first
        },
        Grant {
            nonce: Uuid::nil(),
            ..first
        },
    ] {
        assert_eq!(check(&changed), Err(CLOSED));
        assert_eq!(reply.check(&changed), Err(CLOSED));
    }
}

#[tokio::test]
async fn read_only_empty_or_wrong_first_turn_never_reserves_a_file() {
    let scratch = Scratch::new(&Uuid::new_v4().simple().to_string());
    let host = node(&scratch, "journal-a\n").unwrap();
    host.store()
        .lock()
        .unwrap()
        .replace(&writer(Slot::A, 3))
        .unwrap();
    for mode in [Mode::Inspect, Mode::Retain, Mode::Guard([3; 32])] {
        let call = Open { mode, ..open() };
        let dir = host.state_dir.join("ledger-registration");
        use std::{fs, os::unix::fs::PermissionsExt};
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("manifest.json");
        if path.exists() {
            fs::remove_file(&path).unwrap();
        }
        fs::write(&path, serde_json::to_vec(&call.installation).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        let (mut client, server) = tokio::io::duplex(8192);
        let (mut r, mut w) = tokio::io::split(server);
        let exchange = async {
            send(&mut client, &call).await.unwrap();
            if mode == Mode::Retain {
                let offer: Offer = frame::read(&mut client).await.unwrap();
                assert!(host.store().lock().is_err());
                send(
                    &mut client,
                    &Grant {
                        previous: hash(&offer).unwrap(),
                        nonce: Uuid::new_v4(),
                        digest: [2; 32],
                        phase: Phase::Publish,
                    },
                )
                .await
                .unwrap();
            }
            client.shutdown().await.unwrap();
        };
        let (result, ()) = tokio::join!(
            serve_test_node(&host, call.installation, call.operation, &mut r, &mut w),
            exchange
        );
        assert!(result.is_err());
        drop(w);
        drop(r);
        assert_eq!(client.read(&mut [0]).await.unwrap(), 0);
        assert!(host.store().lock().is_ok());
        for space in [CHOICES, PINS] {
            assert!(!host.state_dir.join(space).try_exists().unwrap());
        }
    }
}

#[test]
fn transaction_holds_are_read_only_and_cannot_skip_either_confirmation() {
    let mode = Mode::Guard([1; 32]);
    let call = Open { mode, ..open() };
    let check = |m: &Open| m.check(Slot::A, call.installation, call.operation);
    check(&call).unwrap();
    let other = Open {
        mode: Mode::Guard([0; 32]),
        ..open()
    };
    assert_eq!(
        other.check(Slot::A, other.installation, other.operation),
        Err(CLOSED)
    );

    for slot in [Slot::A, Slot::B] {
        let phases = sequence(slot, false, mode);
        assert_eq!(
            phases,
            &[
                Phase::Verify,
                Phase::BeforeCommit,
                Phase::Committed,
                Phase::Finish
            ]
        );
        assert!(!sequence(slot, false, Mode::Inspect).contains(&Phase::Committed));
        assert!(!sequence(slot, true, Mode::Retain).contains(&Phase::BeforeCommit));
        for &phase in phases {
            let grant = Grant {
                phase,
                digest: [3; 32],
                nonce: Uuid::new_v4(),
                previous: hash(&call).unwrap(),
            };
            for &expected in phases {
                assert_eq!(
                    grant
                        .check(grant.previous, expected, Some(grant.digest))
                        .is_ok(),
                    phase == expected
                )
            }
        }
    }
}

#[test]
fn a_new_cut_cannot_reuse_a_hold_offer() {
    let mut call = Open {
        mode: Mode::Guard([3; 32]),
        ..open()
    };
    let host = writer(Slot::A, 3);
    let mut offer = Offer {
        request: hash(&call).unwrap(),
        nonce: Uuid::new_v4(),
        host: String::from_utf8(host.encode()).unwrap(),
        existing: None,
    };
    assert_eq!(offer.check(&call), Err(CLOSED));
    offer.existing = Some([4; 32]);
    assert_eq!(offer.check(&call).unwrap(), host);
    for mode in [Mode::Inspect, Mode::Retain, Mode::Guard([5; 32])] {
        call.mode = mode;
        assert_eq!(offer.check(&call), Err(CLOSED));
    }
}

#[test]
fn the_standby_cannot_substitute_or_duplicate_the_primary_cut() {
    let scratch = Scratch::new(&Uuid::new_v4().simple().to_string());
    use std::{fs, os::unix::fs::PermissionsExt};
    let slot = scratch.0.join("state/slot_b");
    fs::create_dir_all(&slot).unwrap();
    fs::set_permissions(&slot, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir_all(scratch.0.join("journal/slot_b")).unwrap();
    let host = node(&scratch, "journal-b\n").unwrap();
    let id = Uuid::new_v4();
    let change = host.changing_slot().unwrap();
    let dir = change.directory();
    let uid = host.state_owner();
    let check = |slot| remote::guard::check_cut(dir, uid, slot, id, [3; 32]);
    assert!(check(Slot::B).is_ok());
    assert_eq!(check(Slot::A), Err(CLOSED));
    let (_, pins) = Directory::store(dir, uid, true).unwrap();
    pins.create(&id.to_string())
        .unwrap()
        .write_all(b"stray")
        .unwrap();
    assert_eq!(check(Slot::B), Err(CLOSED));
    assert_eq!(check(Slot::A), Err(CLOSED));
}

#[test]
fn the_primary_needs_both_receipts_and_the_exact_file() {
    let scratch = Scratch::new(&Uuid::new_v4().simple().to_string());
    let host = node(&scratch, "journal-a\n").unwrap();
    let id = Uuid::new_v4();
    let name = id.to_string();
    let change = host.changing_slot().unwrap();
    let dir = change.directory();
    let uid = host.state_owner();
    let (bodies, pins) = Directory::store(dir, uid, true).unwrap();
    let receipt = b"pinned";
    let body = b"payload";
    let key = Sha256::new()
        .chain_update(b"metrilark-choice-cut-v1\0")
        .chain_update(Sha256::digest(receipt))
        .chain_update((body.len() as u64).to_be_bytes())
        .chain_update(Sha256::digest(body))
        .finalize()
        .into();
    let check = || remote::guard::check_cut(dir, uid, Slot::A, id, key);
    bodies
        .install(&name, |op| {
            op.create("manifest.json")?.write_all(receipt)?;
            op.create("body.ndjson")?.write_all(body)
        })
        .unwrap();
    assert_eq!(check(), Err(CLOSED));
    pins.create(&name).unwrap().write_all(receipt).unwrap();
    assert!(check().is_ok());
    let folder = bodies.find(&name).unwrap().unwrap();
    for (file, replacement) in [
        ("manifest.json", b"edited".as_slice()),
        ("body.ndjson", b"changed"),
    ] {
        let path = host.state_dir.join("first-cuts").join(&name).join(file);
        let saved = host.state_dir.join("saved");
        std::fs::rename(&path, &saved).unwrap();
        folder.create(file).unwrap().write_all(replacement).unwrap();
        assert_eq!(check(), Err(CLOSED));
        std::fs::rename(saved, path).unwrap();
        assert!(check().is_ok());
    }
}

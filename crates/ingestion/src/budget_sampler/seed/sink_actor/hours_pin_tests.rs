#![allow(clippy::unwrap_used)]
use super::super::tests::setup;
use super::*;
use std::fs as disk;
use std::os::unix::fs::{PermissionsExt as _, symlink};

#[test]
fn pinned_bytes_require_the_original_operation_source_and_value() {
    let (_root, cfg, store, op, target) = setup("hours-pin");
    let bytes = b"private projection";
    let pin = SeedStore::hours_manifest_pin(bytes).unwrap();
    let source = ReceiptRef {
        id: Uuid::new_v4(),
        sha256: [5; 32],
    };
    let expected = binding(op, target, source, pin).unwrap();
    let dir = store.window_directory(op, target, true).unwrap().unwrap();
    store.publish_hours(&dir, bytes, expected, pin).unwrap();
    assert!(store.publish_hours(&dir, bytes, expected, pin).is_err());
    let reopened = SeedStore::open(&cfg, cfg.producer_uid).unwrap();
    let dir = reopened
        .window_directory(op, target, false)
        .unwrap()
        .unwrap();
    assert_eq!(read(&dir, expected, pin).unwrap(), bytes);
    assert!(read(&dir, expected, [8; 32]).is_err());
    for wrong in [
        binding(Uuid::new_v4(), target, source, pin),
        binding(op, Origin { epoch: 2, ..target }, source, pin),
        binding(
            op,
            target,
            ReceiptRef {
                id: Uuid::new_v4(),
                ..source
            },
            pin,
        ),
    ] {
        assert!(read(&dir, wrong.unwrap(), pin).is_err());
    }
    assert!(SeedStore::hours_manifest_pin(&[]).is_err());
    assert!(SeedStore::hours_manifest_pin(&vec![1; LIMIT as usize + 1]).is_err());
}

#[test]
fn partial_or_nonprivate_inventory_cannot_be_read_or_replaced() {
    for case in 0..8 {
        let (_root, _cfg, store, op, target) = setup("hours-damage");
        let dir = store.window_directory(op, target, true).unwrap().unwrap();
        let base = store.directory(target.dataset_id, op);
        let bytes = b"initial";
        let pin = SeedStore::hours_manifest_pin(bytes).unwrap();
        let expected = [7; 32];
        store.publish_hours(&dir, bytes, expected, pin).unwrap();
        let body = base.join(BODY);
        match case {
            0 => disk::remove_file(&body).unwrap(),
            1 => disk::remove_file(base.join(RESERVE)).unwrap(),
            2 => disk::write(&body, b"changed").unwrap(),
            3 => disk::write(base.join(RESERVE), [9; 32]).unwrap(),
            4 => disk::set_permissions(&body, disk::Permissions::from_mode(0o644)).unwrap(),
            5 => disk::hard_link(&body, base.join("alias")).unwrap(),
            6 => {
                let temp = base.join("saved");
                disk::rename(&body, &temp).unwrap();
                symlink(temp, &body).unwrap();
            }
            _ => create(&dir, TEMP, bytes).unwrap(),
        }
        assert!(read(&dir, expected, pin).is_err());
        assert!(store.publish_hours(&dir, bytes, expected, pin).is_err());
    }
}

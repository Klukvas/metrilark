#![allow(clippy::unwrap_used)]
use super::super::super::{SinkConfig, tests::Root};
use super::{
    BODY, Closed, File, LIMIT, LiveBaseline, Origin, Proof, RESERVE, SeedStore, Status, TEMP, Uuid,
    digest,
};
use crate::budget_sampler::seed::{Cursor, Position};
use std::fs as disk;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};

pub(super) fn setup(name: &str) -> (Root, SinkConfig, SeedStore, Uuid, Origin) {
    let root = Root::new(name);
    let mut config = root.config(0);
    // macOS may spell its system temporary path through /var.
    config.root = config.root.canonicalize().unwrap();
    let store = SeedStore::open(&config, config.producer_uid).unwrap();
    let target = Origin {
        dataset_id: Uuid::new_v4(),
        activation_id: Uuid::new_v4(),
        epoch: 1,
    };
    (root, config, store, Uuid::new_v4(), target)
}

fn live(op: Uuid, origin: Origin, seq: i64) -> LiveBaseline {
    let cursor = Cursor {
        origin,
        position: Some(Position { txid: 20, seq }),
    };
    let bytes = serde_json::to_string(&(op, cursor, None::<Uuid>, None::<Uuid>)).unwrap();
    let pin = crate::journal_readback::derived_uuid("metrilark-live-window-v1", &[&bytes]);
    LiveBaseline::resume(bytes.as_bytes(), op, origin, pin).unwrap()
}

#[test]
fn marker_reopens_but_cannot_be_substituted_or_reclassified() {
    let (_root, cfg, store, op, target) = setup("marker-retry");
    let baseline = live(op, target, 1);
    let pin = baseline.receipt_id().unwrap();
    assert_eq!(store.window_pin(op, target), Ok(None));
    assert_eq!(
        store.pin_window(op, target, Uuid::nil()),
        Err(Closed::Provenance)
    );
    assert!(store.window_pin(Uuid::nil(), target).is_err());
    store.pin_window(op, target, pin).unwrap();
    let body = store.directory(target.dataset_id, op).join(BODY);
    let ino = disk::metadata(&body).unwrap().ino();
    let reopened = SeedStore::open(&cfg, cfg.producer_uid).unwrap();
    reopened.pin_window(op, target, pin).unwrap();
    assert_eq!(disk::metadata(&body).unwrap().ino(), ino);
    assert_eq!(
        reopened.pin_window(op, target, Uuid::new_v4()),
        Err(Closed::Conflict)
    );
    assert_eq!(
        reopened.pin_live(op, target, &baseline),
        Err(Closed::Conflict)
    );
    assert_eq!(
        reopened.read_live(op, target, pin).unwrap_err(),
        Closed::Conflict
    );
    for other in [
        Origin {
            activation_id: Uuid::new_v4(),
            ..target
        },
        Origin { epoch: 2, ..target },
    ] {
        assert_eq!(reopened.window_pin(op, other), Err(Closed::Conflict));
        assert_eq!(reopened.pin_window(op, other, pin), Err(Closed::Conflict));
    }
    assert_eq!(reopened.window_pin(op, target), Ok(Some(pin)));
    let another = Uuid::new_v4();
    disk::rename(
        store.directory(target.dataset_id, op),
        store.directory(target.dataset_id, another),
    )
    .unwrap();
    assert_eq!(reopened.window_pin(another, target), Err(Closed::Conflict));
}

#[test]
fn initial_live_read_needs_the_external_pin_even_on_retry() {
    let (_root, cfg, store, op, target) = setup("live-retry");
    let baseline = live(op, target, 1);
    let pin = baseline.receipt_id().unwrap();
    assert_eq!(
        store.read_live(op, target, pin).unwrap_err(),
        Closed::Partial
    );
    assert!(store.pin_live(Uuid::new_v4(), target, &baseline).is_err());
    assert!(
        store
            .pin_live(
                op,
                Origin {
                    activation_id: Uuid::new_v4(),
                    ..target
                },
                &baseline
            )
            .is_err()
    );
    assert_eq!(store.window_pin(op, target), Ok(None));
    assert_eq!(store.pin_live(op, target, &baseline), Ok(pin));
    let reopened = SeedStore::open(&cfg, cfg.producer_uid).unwrap();
    assert_eq!(reopened.window_pin(op, target), Err(Closed::Conflict));
    assert_eq!(reopened.pin_window(op, target, pin), Err(Closed::Conflict));
    assert_eq!(
        reopened.pin_live(op, target, &live(op, target, 2)),
        Err(Closed::Conflict)
    );
    assert_eq!(reopened.pin_live(op, target, &baseline), Ok(pin));
    assert_eq!(
        reopened.read_live(op, target, Uuid::new_v4()).unwrap_err(),
        Closed::Conflict
    );
    let restored = reopened.read_live(op, target, pin).unwrap();
    assert_eq!(restored.checkpoint(), baseline.checkpoint());

    // Even an internally consistent outer file cannot authenticate a later
    // checkpoint under the receipt of the first observation.
    let bytes = serde_json::to_vec(&Status {
        operation: op,
        target,
        pin,
        proof: Proof::Live {
            checkpoint: live(op, target, 2).checkpoint().unwrap(),
        },
    })
    .unwrap();
    let dir = store.directory(target.dataset_id, op);
    disk::write(dir.join(BODY), &bytes).unwrap();
    disk::write(dir.join(RESERVE), digest(&bytes)).unwrap();
    assert_eq!(
        reopened.read_live(op, target, pin).unwrap_err(),
        Closed::Conflict
    );
}

#[test]
fn partial_or_noncanonical_status_cannot_be_replaced() {
    let (_root, _cfg, store, _, target) = setup("window-partial");
    for variant in 0..10 {
        let op = Uuid::new_v4();
        let pin = Uuid::new_v4();
        store.pin_window(op, target, pin).unwrap();
        let dir = store.directory(target.dataset_id, op);
        let body = dir.join(BODY);
        let reserve = dir.join(RESERVE);
        match variant {
            0 => disk::remove_file(body).unwrap(),
            1 => disk::remove_file(reserve).unwrap(),
            2 => disk::write(reserve, [0; 32]).unwrap(),
            3 => disk::rename(body, dir.join(TEMP)).unwrap(),
            4 => disk::set_permissions(body, disk::Permissions::from_mode(0o644)).unwrap(),
            5 => File::options()
                .write(true)
                .open(body)
                .unwrap()
                .set_len(LIMIT + 1)
                .unwrap(),
            6 => disk::hard_link(body, dir.join("extra")).unwrap(),
            7 => {
                let mut bytes = disk::read(&body).unwrap();
                bytes.push(b' ');
                disk::write(body, &bytes).unwrap();
                disk::write(reserve, digest(&bytes)).unwrap();
            }
            8 => {
                disk::rename(&body, dir.join("real")).unwrap();
                symlink(dir.join("real"), body).unwrap();
            }
            _ => {
                disk::remove_file(reserve).unwrap();
                disk::rename(body, dir.join(TEMP)).unwrap();
            }
        }
        assert_eq!(
            store.window_pin(op, target),
            Err(Closed::Partial),
            "case {variant}"
        );
        assert_eq!(store.pin_window(op, target, pin), Err(Closed::Partial));
        assert_eq!(
            store.pin_live(op, target, &live(op, target, 1)),
            Err(Closed::Partial)
        );
    }
}

#[test]
fn unsafe_paths_and_space_refusals_do_not_start_publication() {
    let (_root, mut cfg, store, op, target) = setup("window-dir");
    let pin = Uuid::new_v4();
    cfg.min_free_bytes = u64::MAX;
    let full = SeedStore::open(&cfg, cfg.producer_uid).unwrap();
    assert_eq!(full.pin_window(op, target, pin), Err(Closed::Cap));
    assert_eq!(store.window_pin(op, target), Ok(None));
    let dataset = cfg.root.join(target.dataset_id.to_string());
    symlink(&cfg.root, &dataset).unwrap();
    assert_eq!(store.pin_window(op, target, pin), Err(Closed::Partial));
    assert!(!cfg.root.join(op.to_string()).exists());
    disk::remove_file(&dataset).unwrap();
    disk::create_dir(&dataset).unwrap();
    disk::set_permissions(&dataset, disk::Permissions::from_mode(0o700)).unwrap();
    symlink(&cfg.root, dataset.join(op.to_string())).unwrap();
    assert_eq!(store.pin_window(op, target, pin), Err(Closed::Partial));
    assert!(!cfg.root.join(BODY).exists());
}

#[test]
fn concurrent_different_markers_cannot_both_win() {
    let (_root, _cfg, store, op, target) = setup("window-race");
    let pins = [Uuid::new_v4(), Uuid::new_v4()];
    let barrier = std::sync::Barrier::new(2);
    let publish = |pin| {
        barrier.wait();
        store.pin_window(op, target, pin)
    };
    let results = std::thread::scope(|s| {
        let other = s.spawn(|| publish(pins[0]));
        let result = publish(pins[1]);
        [other.join().unwrap(), result]
    });
    let winner = store.window_pin(op, target).unwrap().unwrap();
    for (pin, result) in pins.into_iter().zip(results) {
        assert_eq!(result.is_ok(), pin == winner);
    }
}

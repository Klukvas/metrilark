use super::*;
use crate::journal_readback::inventory::{Bootstrap, Fork};
use uuid::Uuid;

fn item(no: i64, leaf: u32, rel: u32, kind: RelationKind, fork: Fork, size: i64) -> Item {
    Item {
        item_no: no,
        leaf_oid: leaf,
        relation_oid: rel,
        kind,
        tablespace_oid: 0,
        relfilenode: rel + 1000,
        fork,
        segment: 0,
        size_bytes: size,
        allocated_bytes: size,
    }
}

fn items() -> Vec<Item> {
    vec![
        item(1, 100, 100, RelationKind::Heap, Fork::Main, 65536),
        item(2, 100, 100, RelationKind::Heap, Fork::Fsm, 24576),
        item(3, 100, 101, RelationKind::Index, Fork::Main, 57344),
        item(4, 100, 102, RelationKind::Toast, Fork::Main, 0),
        item(5, 100, 103, RelationKind::ToastIndex, Fork::Main, 8192),
        item(6, 200, 200, RelationKind::Heap, Fork::Main, 40960),
        item(7, 200, 201, RelationKind::Index, Fork::Main, 49152),
        item(8, 200, 202, RelationKind::Toast, Fork::Main, 0),
        item(9, 200, 203, RelationKind::ToastIndex, Fork::Main, 8192),
    ]
}

fn manifest() -> Manifest {
    Manifest {
        bootstrap: Bootstrap {
            dataset_id: Uuid::nil(),
            bootstrap_at_us: 0,
            system_identifier: "1".into(),
            active_slot: "slot_a".into(),
            incarnation: Uuid::nil(),
        },
        operation_id: Uuid::nil(),
        dataset_id: Uuid::nil(),
        activation_id: Uuid::nil(),
        event_key_leaf_oid: 100,
        business_key_leaf_oid: 200,
        inventory_count: 9,
        manifest_sha256: String::new(),
        captured_at_us: 0,
        event_key_deadline_us: 0,
        business_key_deadline_us: 0,
        database_oid: 5,
        database_tablespace: "pg_default".into(),
        segment_size: 1 << 30,
        block_size: 8192,
        fence_lsn: None,
        phases: Vec::new(),
    }
}

fn file(size: i64) -> Observation {
    let size = u64::try_from(size).expect("size");
    Observation::File {
        size,
        blocks: size / 512,
        inode: 1,
    }
}

fn catalog(items: &[Item]) -> CatalogSet {
    items
        .iter()
        .map(|item| (item.relation_oid, item.kind, item.relfilenode))
        .collect()
}

fn run(
    phase: ActorPhase,
    observations: &[Observation],
    extras: &[&str],
    catalog_set: Option<&CatalogSet>,
    replay: bool,
) -> Verdict {
    let manifest = manifest();
    let items = items();
    let extras: BTreeSet<String> = extras.iter().map(|name| (*name).to_owned()).collect();
    classify(
        phase,
        &Inputs {
            manifest: &manifest,
            items: &items,
            observations,
            extra_paths: &extras,
            catalog: catalog_set,
            replay_reached: replay,
        },
    )
}

#[test]
fn pre_drop_requires_catalog_files_sizes_and_main_rule() {
    let items = items();
    let complete: Vec<Observation> = items.iter().map(|item| file(item.size_bytes)).collect();
    let full = catalog(&items);
    assert_eq!(
        run(ActorPhase::PreDrop, &complete, &[], Some(&full), false),
        pass("complete")
    );
    let mut missing_toast = full.clone();
    missing_toast.remove(&(202, RelationKind::Toast, 1202));
    assert_eq!(
        run(
            ActorPhase::PreDrop,
            &complete,
            &[],
            Some(&missing_toast),
            false
        ),
        fail("catalog_mismatch")
    );
    assert_eq!(
        run(
            ActorPhase::PreDrop,
            &complete,
            &["1100_vm"],
            Some(&full),
            false
        ),
        fail("inventory_incomplete")
    );
    let mut absent = complete.clone();
    absent[1] = Observation::Absent;
    assert_eq!(
        run(ActorPhase::PreDrop, &absent, &[], Some(&full), false),
        fail("inventory_path_missing")
    );
    let mut link = complete.clone();
    link[2] = Observation::NotRegular;
    assert_eq!(
        run(ActorPhase::PreDrop, &link, &[], Some(&full), false),
        fail("path_not_regular")
    );
    let mut grown = complete.clone();
    grown[0] = file(73728);
    assert_eq!(
        run(ActorPhase::PreDrop, &grown, &[], Some(&full), false),
        fail("size_mismatch")
    );
    let mut blocks = complete.clone();
    blocks[3] = Observation::File {
        size: 0,
        blocks: 8,
        inode: 2,
    };
    assert_eq!(
        run(ActorPhase::PreDrop, &blocks, &[], Some(&full), false),
        fail("empty_main_with_blocks")
    );
    assert_eq!(
        run(ActorPhase::PreDrop, &complete, &[], None, false),
        fail("catalog_missing")
    );
}

#[test]
fn primary_allows_only_zero_main_segment_zero_tombstones() {
    let items = items();
    let tombstones: Vec<Observation> = items
        .iter()
        .map(|item| {
            if item.is_main_segment_zero() {
                Observation::File {
                    size: 0,
                    blocks: 0,
                    inode: 3,
                }
            } else {
                Observation::Absent
            }
        })
        .collect();
    assert_eq!(
        run(ActorPhase::Primary, &tombstones, &[], None, false),
        pass("released")
    );
    let all_absent = vec![Observation::Absent; items.len()];
    assert_eq!(
        run(ActorPhase::Primary, &all_absent, &[], None, false),
        pass("released")
    );
    let mut blocks = tombstones.clone();
    blocks[0] = Observation::File {
        size: 0,
        blocks: 8,
        inode: 3,
    };
    assert_eq!(
        run(ActorPhase::Primary, &blocks, &[], None, false),
        fail("tombstone_blocks")
    );
    let mut bytes = tombstones.clone();
    bytes[0] = file(8192);
    assert_eq!(
        run(ActorPhase::Primary, &bytes, &[], None, false),
        fail("tombstone_bytes")
    );
    let mut fsm = tombstones.clone();
    fsm[1] = file(24576);
    assert_eq!(
        run(ActorPhase::Primary, &fsm, &[], None, false),
        fail("orphan_file")
    );
    assert_eq!(
        run(ActorPhase::Primary, &tombstones, &["1100.1"], None, false),
        fail("orphan_path")
    );
}

#[test]
fn standby_needs_replay_and_every_path_absent() {
    let absent = vec![Observation::Absent; items().len()];
    assert_eq!(
        run(ActorPhase::Standby, &absent, &[], None, true),
        pass("absent")
    );
    assert_eq!(
        run(ActorPhase::Standby, &absent, &[], None, false),
        fail("replay_behind")
    );
    let mut tombstone = absent.clone();
    tombstone[0] = Observation::File {
        size: 0,
        blocks: 0,
        inode: 4,
    };
    assert_eq!(
        run(ActorPhase::Standby, &tombstone, &[], None, true),
        fail("file_remains")
    );
    assert_eq!(
        run(ActorPhase::Standby, &absent[..3], &[], None, true),
        fail("observation_count")
    );
}

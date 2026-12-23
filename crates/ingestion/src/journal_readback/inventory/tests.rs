use super::*;
use std::collections::BTreeSet;

fn manifest(items: &[Item]) -> Manifest {
    let mut manifest = Manifest {
        bootstrap: Bootstrap {
            dataset_id: Uuid::from_u128(1),
            bootstrap_at_us: 0,
            system_identifier: "7".into(),
            active_slot: "slot_a".into(),
            incarnation: Uuid::from_u128(2),
        },
        operation_id: Uuid::from_u128(0x1111),
        dataset_id: Uuid::from_u128(1),
        activation_id: Uuid::from_u128(3),
        event_key_leaf_oid: 100,
        business_key_leaf_oid: 200,
        inventory_count: i64::try_from(items.len()).expect("len"),
        manifest_sha256: String::new(),
        captured_at_us: 1_794_909_861_942_144,
        event_key_deadline_us: 1_794_909_861_942_144 + 660_000_000,
        business_key_deadline_us: 1_794_909_861_942_144 + 1_320_000_000,
        database_oid: 16384,
        database_tablespace: "pg_default".into(),
        segment_size: 1 << 30,
        block_size: 8192,
        fence_lsn: None,
        phases: Vec::new(),
    };
    manifest.manifest_sha256 = digest_hex(&manifest, items);
    manifest
}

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

fn complete() -> Vec<Item> {
    vec![
        item(1, 100, 100, RelationKind::Heap, Fork::Main, 65536),
        item(2, 100, 100, RelationKind::Heap, Fork::Fsm, 24576),
        item(3, 100, 101, RelationKind::Index, Fork::Main, 57344),
        item(4, 100, 102, RelationKind::Toast, Fork::Main, 0),
        item(5, 100, 103, RelationKind::ToastIndex, Fork::Main, 8192),
        item(6, 200, 200, RelationKind::Heap, Fork::Main, 0),
        item(7, 200, 201, RelationKind::Index, Fork::Main, 8192),
        item(8, 200, 202, RelationKind::Toast, Fork::Main, 0),
        item(9, 200, 203, RelationKind::ToastIndex, Fork::Main, 8192),
    ]
}

#[test]
fn digest_text_matches_the_sql_canonical_form() {
    let items = complete();
    let text = digest_text(&manifest(&items), &items[..1]);
    assert_eq!(
        text,
        "v1|00000000-0000-0000-0000-000000001111|00000000-0000-0000-0000-000000000001|\
00000000-0000-0000-0000-000000000003|100|200|1|1794909861942144|1794910521942144|1794911181942144\n\
1|100|100|heap|0|1100|main|0|65536|65536"
    );
}

#[test]
fn complete_inventory_verifies_and_every_omission_fails() {
    let items = complete();
    let manifest = manifest(&items);
    assert_eq!(verify(&manifest, &items), Ok(()));
    for (index, expected) in [
        (2usize, "inventory_incomplete"),
        (3, "inventory_incomplete"),
        (0, "main_segment_missing"),
    ] {
        let mut partial = items.clone();
        partial.remove(index);
        for (position, item) in partial.iter_mut().enumerate() {
            item.item_no = i64::try_from(position + 1).expect("no");
        }
        let manifest = self::manifest(&partial);
        let error = verify(&manifest, &partial).expect_err("omission");
        assert!(
            error == expected || error == "inventory_incomplete",
            "{index}: {error}"
        );
    }
    let mut foreign = items.clone();
    foreign[1].tablespace_oid = 1664;
    assert_eq!(verify(&manifest, &foreign), Err("foreign_tablespace"));
    let mut substituted = items.clone();
    substituted[2].relfilenode += 1;
    assert_eq!(verify(&manifest, &substituted), Err("manifest_digest"));
    assert_eq!(verify(&manifest, &items[..8]), Err("inventory_count"));
}

#[test]
fn main_fork_rule_per_leaf_index_block_and_empty_blocks() {
    let items = complete();
    let manifest = manifest(&items);
    let sizes = |item: &Item| {
        Some((
            u64::try_from(item.size_bytes).expect("size"),
            u64::try_from(item.size_bytes / 512).expect("blocks"),
        ))
    };
    assert_eq!(main_fork_rule(&manifest, &items, sizes), Ok(()));
    // Business leaf: heap 0, index exactly one block: still > 0 in total.
    let small = |item: &Item| {
        if item.relation_oid == 201 {
            Some((8191, 16))
        } else {
            sizes(item)
        }
    };
    assert_eq!(
        main_fork_rule(&manifest, &items, small),
        Err("index_main_below_block")
    );
    let empty_blocks = |item: &Item| {
        if item.relation_oid == 200 {
            Some((0, 8))
        } else {
            sizes(item)
        }
    };
    assert_eq!(
        main_fork_rule(&manifest, &items, empty_blocks),
        Err("empty_main_with_blocks")
    );
    // A leaf with every main fork empty fails already on its btree index.
    let all_empty = |item: &Item| {
        if item.leaf_oid == 200 {
            Some((0, 0))
        } else {
            sizes(item)
        }
    };
    assert_eq!(
        main_fork_rule(&manifest, &items, all_empty),
        Err("index_main_below_block")
    );
    assert_eq!(
        main_fork_rule(&manifest, &items, |_| None),
        Err("main_missing")
    );
}

#[test]
fn paths_are_computed_and_prefix_matching_is_exact() {
    let mut item = complete()[1].clone();
    assert_eq!(item.relative_path(16384), "base/16384/1100_fsm");
    item.segment = 3;
    item.fork = Fork::Main;
    assert_eq!(item.file_name(), "1100.3");
    let filenodes: BTreeSet<u32> = [1100, 1101].into();
    for name in ["1100", "1100.1", "1100_fsm", "1100_vm.2", "1101_init"] {
        assert!(belongs_to(name, &filenodes), "{name}");
    }
    for name in [
        "11000",
        "1102",
        "1100.",
        "1100.x",
        "1100_map",
        "x1100",
        "_fsm",
        "1100_fsm_vm",
        "PG_VERSION",
        "..",
        "1100/..",
    ] {
        assert!(!belongs_to(name, &filenodes), "{name}");
    }
}

#[test]
fn header_parsing_rejects_missing_or_foreign_fields() {
    let bootstrap = r#"{"dataset_id":"00000000-0000-0000-0000-000000000001","bootstrap_at_us":5,"system_identifier":"123","active_slot":"slot_a","incarnation":"00000000-0000-0000-0000-000000000002"}"#;
    assert_eq!(
        Bootstrap::from_header(bootstrap)
            .expect("bootstrap")
            .bootstrap_at_us,
        5
    );
    assert_eq!(
        Bootstrap::from_header(&bootstrap.replace("\"123\"", "\"-1\"")),
        Err(HeaderError("system_identifier"))
    );
    assert_eq!(
        Bootstrap::from_header("{}"),
        Err(HeaderError("system_identifier"))
    );
    assert_eq!(Manifest::from_header("[]"), Err(HeaderError("phases")));
}

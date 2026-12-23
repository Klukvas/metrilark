use super::*;
use std::path::PathBuf;

fn binding() -> Binding {
    Binding {
        operation_id: Uuid::from_u128(0x1111),
        phase: ActorPhase::Primary,
        node_slot: NodeSlot::A,
        manifest_sha256: "ab".repeat(32),
        fence_lsn: Some("0/3000060".into()),
    }
}

fn body(passed: bool) -> Body {
    Body {
        node_incarnation: Uuid::from_u128(2),
        system_identifier: "7709079141189378097".into(),
        pgdata: "/var/lib/postgresql/18/docker".into(),
        database_oid: 16384,
        inventory_count: 1,
        replay_lsn: None,
        observations: vec![Observed {
            item_no: 1,
            path: "base/16384/16400".into(),
            observation: Observation::File {
                size: 0,
                blocks: 0,
                inode: 9,
            },
        }],
        extra_paths: Vec::new(),
        checkpoint: None,
        passed,
        code: if passed { "ok" } else { "tombstone_blocks" },
        observed_at_us: 1,
        timings: "product".into(),
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "metrilark-readback-receipt-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    dir.canonicalize().expect("canonical")
}

#[test]
fn render_verify_roundtrip_binds_the_request() {
    let bytes = render(&binding(), &body(true));
    let receipt = verify(
        &bytes,
        Uuid::from_u128(0x1111),
        ActorPhase::Primary,
        &"ab".repeat(32),
    )
    .expect("valid");
    assert!(receipt.passed);
    assert_eq!(receipt.binding, binding());
    assert_eq!(receipt.receipt_id, binding().receipt_id());
    assert_eq!(
        verify(
            &bytes,
            Uuid::from_u128(0x2222),
            ActorPhase::Primary,
            &"ab".repeat(32)
        ),
        Err("receipt_binding")
    );
    assert_eq!(
        verify(
            &bytes,
            Uuid::from_u128(0x1111),
            ActorPhase::Standby,
            &"ab".repeat(32)
        ),
        Err("receipt_binding")
    );
    assert_eq!(
        verify(
            &bytes,
            Uuid::from_u128(0x1111),
            ActorPhase::Primary,
            &"cd".repeat(32)
        ),
        Err("receipt_binding")
    );
    let forged = String::from_utf8(bytes).expect("utf8").replace(
        &binding().receipt_id().to_string(),
        &Uuid::nil().to_string(),
    );
    assert_eq!(
        verify(
            forged.as_bytes(),
            Uuid::from_u128(0x1111),
            ActorPhase::Primary,
            &"ab".repeat(32)
        ),
        Err("receipt_id")
    );
}

#[test]
fn store_once_returns_the_same_receipt_and_refuses_other_content() {
    let dir = temp_dir("store");
    let fd = files::open_directory(&dir).expect("open");
    let first = render(&binding(), &body(true));
    assert_eq!(store_once(&fd, &binding(), &first), Ok(first.clone()));
    // A repeated call with a fresh observation returns the stored receipt.
    let later = render(&binding(), &body(false));
    assert_eq!(store_once(&fd, &binding(), &later), Ok(first.clone()));
    // Another binding under the same name (forged file) is a conflict.
    let mut other = binding();
    other.fence_lsn = Some("0/4000000".into());
    assert_eq!(
        store_once(&fd, &other, &render(&other, &body(true))),
        Err(StoreError::Conflict)
    );
    assert_eq!(
        std::fs::read(dir.join(binding().file_name())).expect("read"),
        first
    );
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn derived_ids_are_version_8_and_stable() {
    let id = derived_uuid("domain", &["a", "b"]);
    assert_eq!(id.get_version_num(), 8);
    assert_eq!(id, derived_uuid("domain", &["a", "b"]));
    assert_ne!(id, derived_uuid("domain", &["ab"]));
}

//! Selection faults before replacing the disposable control database.
use super::*;
use metrilark_ops::backup::ledger::PlannedLedger;

pub(super) async fn save(
    root: &std::path::Path,
    node: Node,
    operation: Uuid,
    selected: PlannedLedger,
    other: PlannedLedger,
) {
    use cut_store::selection::{retain, retain_pair, standby_pin};
    let peers = nodes();
    let standby = setup_node(root.join("store-standby"), Slot::B);
    for (host, install) in [(&node, id(1)), (&standby, id(2))] {
        let dir = host.state_dir.join("ledger-registration");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let file = dir.join("manifest.json");
        fs::write(&file, serde_json::to_vec(&install).unwrap()).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
    }
    let mut candidate = HostRecord {
        slot: Slot::B,
        state: State::Eligible,
        volume_incarnation: id(78),
        assignment: Some(id(79)),
        registered_lsn: Some("0/1".into()),
        ..node.record().unwrap().unwrap()
    };
    let pool = crate::archive_run::journal().await;
    let save = async || Box::pin(retain_pair(&node, &standby, operation, &selected, &pool)).await;
    let fresh = || {
        for host in [&node, &standby] {
            for space in ["ledger-choices", "ledger-choice-pins"] {
                assert!(!host.state_dir.join(space).try_exists().unwrap());
            }
        }
    };
    candidate.assignment = Some(id(80));
    standby.store().lock().unwrap().replace(&candidate).unwrap();
    assert!(save().await.is_err());
    fresh();
    candidate.assignment = Some(id(79));
    standby.store().lock().unwrap().replace(&candidate).unwrap();
    let worker = metrilark_ops::restore::journal::rollback::CursorLead::take(&pool)
        .await
        .unwrap();
    assert!(save().await.is_err());
    fresh();
    worker.release().await;
    Box::pin(transport::save(
        &peers, &node, &standby, operation, &selected, &pool,
    ))
    .await;
    pool.close().await;
    let node = load_node(root.join("store-initial"));
    let standby = load_node(root.join("store-standby"));
    let pool = crate::archive_run::journal().await;
    let save = async || Box::pin(retain_pair(&node, &standby, operation, &selected, &pool)).await;
    let files = || {
        [&node, &standby].map(|host| {
            ["ledger-choices", "ledger-choice-pins"].map(|space| {
                let path = host.state_dir.join(space).join(operation.to_string());
                let m = fs::metadata(&path).unwrap();
                (m.ino(), m.modified().unwrap(), fs::read(path).unwrap())
            })
        })
    };
    let original = files();
    let remote = async |choice: &PlannedLedger| {
        Box::pin(cut_store::selection::wire::retain_remote(
            &peers, operation, choice, &pool,
        ))
        .await
    };
    remote(&selected).await.unwrap();
    assert!(remote(&other).await.is_err());
    assert_eq!(original, files());
    assert_ne!(original[0][0].0, original[1][0].0);
    assert_eq!(original[0][0].2, original[1][0].2);
    assert_eq!(original[0][1].2, original[1][1].2);
    assert!(
        Box::pin(retain_pair(&node, &standby, operation, &other, &pool))
            .await
            .is_err()
    );
    assert!(retain(&node, operation, &selected).is_err());
    save().await.unwrap();
    assert_eq!(original, files());
    for host in [&node, &standby] {
        let claimed = host
            .state_dir
            .join("ledger-choice-pins")
            .join(operation.to_string());
        let missing = claimed.with_extension("offline");
        fs::rename(&claimed, &missing).unwrap();
        assert!(save().await.is_err());
        assert!(remote(&selected).await.is_err());
        assert!(!claimed.try_exists().unwrap());
        fs::rename(&missing, &claimed).unwrap();
    }
    assert_eq!(original, files());
    let offline = root.join("primary-offline");
    fs::rename(root.join("store-initial"), &offline).unwrap();
    assert_eq!(
        standby_pin(&standby, operation).unwrap(),
        *selected.copy().pin()
    );
    assert!(save().await.is_err());
    assert!(!root.join("store-initial").try_exists().unwrap());
    fs::rename(offline, root.join("store-initial")).unwrap();
    pool.close().await;
}

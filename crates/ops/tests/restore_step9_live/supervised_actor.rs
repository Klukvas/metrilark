//! Test actor. Drop and reopen the same private slot across process exits.
use super::*;
use metrilark_ops::restore::verify::ledger::transport::{Inventory, LiveCheckpoint};

fn inventory_for(op: &Operation, original: &Original) -> Inventory {
    let request = fixture::request(op);
    let day = request.from_hour.date_naive();
    Inventory {
        request,
        required_cut: Some(Position {
            txid: 202,
            seq: 202,
        }),
        scope_pin: original.scope,
        window: WindowConsistency::NotApplicable(NotApplicable {
            restore_operation_id: op.operation_id,
            status_receipt_id: original.pin,
            active: OriginIdentity {
                dataset_id: op.target.dataset_id,
                activation_id: op.target.activation_id,
                epoch: 1,
            },
            source_identity_matches: true,
            current_identity_matches: true,
            no_new_seed_operation: true,
            organization_scope: OrganizationScope::All,
        }),
        archive_from: day,
        archive_through: day,
        archive_digests: BTreeMap::from([(day, [11; 32])]),
        sealed_usage: vec![],
        organizations: [id(7)].into_iter().collect(),
        exclusions: vec![],
    }
}

pub(super) async fn exercise(run: Uuid, case: &str) {
    for name in [
        PASSWORD,
        JOURNAL_PASSWORD,
        WRITER_PASSWORD,
        "METRILARK__CONTROL_DB__PASSWORD",
        "PAIR_ADMIN",
    ] {
        assert!(env::var(name).is_err());
    }
    let (original, prior): (Original, Option<Saved>) =
        serde_json::from_str(&env::var("PAIR_ORIGINAL").unwrap()).unwrap();
    let op = fixture::live(&original.seal);
    for path in [
        "/run/secrets/control-pg-ledger-writer",
        "/run/secrets/journal-budget-sampler",
    ] {
        assert!(fs::File::open(path).is_err());
    }
    if prior.is_some() {
        let audit = format!("/tmp/{}.checkpoint", original.slot);
        assert_eq!(
            fs::File::open(audit).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }
    let root = PathBuf::from("/vault").join(original.slot.to_string());
    let group = root.join(op.target.dataset_id.to_string());
    let slot = group.join(op.operation_id.to_string());
    if case == "hold" {
        for dir in [&root, &group, &slot] {
            fs::DirBuilder::new().mode(0o700).create(dir).unwrap();
        }
    }
    let store = SeedStore::open(
        &SinkConfig {
            root: root.clone(),
            producer_uid: JOURNAL,
            min_free_bytes: MIN_FREE_BYTES,
        },
        ACTOR,
    )
    .unwrap();
    // The isolated tmpfs, not the first process exit, owns cleanup.
    let files = std::mem::ManuallyDrop::new(Files { root, slot });
    let phase = if matches!(case, "capture" | "changed") {
        Phase::Verify
    } else {
        Phase::Confirm
    };
    let activation = Activation::direct(&store, phase).await.unwrap();
    let inventory = inventory_for(&op, &original);
    let saved = if let Some((exposure, bytes, reference)) = prior {
        let replay = LiveCheckpoint::resume(
            &bytes,
            reference,
            &op,
            exposure,
            original.pin,
            original.scope,
        )
        .unwrap();
        let result = replay.read(&store, inventory, activation).await;
        if case == "regressed" {
            assert!(matches!(result, Err(Closed::Session)));
            None
        } else {
            let snapshot = result.unwrap();
            let cut = snapshot.required_cut.unwrap();
            assert_eq!(snapshot.cp_receipt.cut, Some(cut));
            let counts = [HourCount {
                hour_utc: op.scope.from_hour,
                organization_id: id(7),
                project_id: Some(id(8)),
                units: 14,
            }];
            let evidence = hourly_evidence(&snapshot.request, cut, &snapshot.source);
            assert_eq!(
                verify15(
                    &snapshot.request,
                    &evidence,
                    &snapshot.window,
                    &counts,
                    &[op.scope.from_hour]
                ),
                Verify15::Pass
            );
            Some((exposure, bytes, reference))
        }
    } else if matches!(case, "hold" | "repeat" | "lost") {
        let (_, journal) = operation(&original.seal);
        if case == "hold" {
            store.pin_source_intent(&op, id(77)).unwrap();
            inputs(&files, &op, &original.seal);
        }
        if case == "lost" {
            for name in ["window.reserve", "window.body"] {
                fs::remove_file(files.slot.join(name)).unwrap();
            }
            assert!(BeforeArchive::resume(&store, &op, original.exposure.unwrap()).is_err());
        }
        let result =
            services::before_archive(&store, &op, &journal, id(77), None, activation).await;
        if case == "lost" {
            assert!(matches!(result, Err(Closed::Partial)));
            assert!(!files.slot.join("window.reserve").exists());
            assert!(!files.slot.join("window.body").exists());
        } else {
            let exposure = result.unwrap().freeze(&store).unwrap();
            let record = store
                .read_prearchive(op.operation_id, op.target, exposure)
                .unwrap();
            assert_eq!(record.live_window, Some(original.pin));
            if let Some(expected) = original.exposure {
                assert_eq!(exposure, expected);
            } else {
                let path = format!("/vault/{}.exposure", original.slot);
                fs::write(path, serde_json::to_vec(&exposure).unwrap()).unwrap();
            }
        }
        None
    } else {
        let exposure = original.exposure.unwrap();
        BeforeArchive::resume(&store, &op, exposure).unwrap();
        let result =
            services::capture_live_pair(&store, &op, exposure, original.pin, inventory, activation)
                .await;
        if case == "changed" {
            assert_eq!(result, Err(Closed::Session));
            assert!(!files.slot.join("seed_verification.receipt").exists());
            assert!(!files.slot.join("seed_verification.body").exists());
            None
        } else {
            let (bytes, reference) = result.unwrap().encode().unwrap();
            Some((exposure, bytes, reference))
        }
    };
    fs::write(
        format!("/vault/{run}.json"),
        serde_json::to_vec(&saved).unwrap(),
    )
    .unwrap();
}

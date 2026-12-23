#![allow(clippy::unwrap_used)]
use super::*;
use sha2::{Digest, Sha256};

use super::super::Reservation;

fn reservation() -> Reservation {
    Reservation {
        operation_id: Uuid::new_v4(),
        pause: Uuid::new_v4(),
        applied: Uuid::new_v4(),
        prior: [21; 32],
        archive: Some([48; 32]),
        manifest: None,
        organizations: [6; 32],
        scope: None,
    }
}

#[test]
fn actor_pins_are_mandatory_and_cannot_override_the_initial_reservation() {
    let pins = Pins {
        scope: [45; 32],
        manifest: [28; 32],
    };
    let mut record = reservation();
    let original = record.digest(Some(pins)).unwrap();
    assert!(record.digest(None).is_err());
    for change in [
        Pins {
            scope: [0; 32],
            ..pins
        },
        Pins {
            manifest: [0; 32],
            ..pins
        },
    ] {
        assert!(record.digest(Some(change)).is_err());
    }
    for change in [
        Pins {
            scope: [15; 32],
            ..pins
        },
        Pins {
            manifest: [8; 32],
            ..pins
        },
    ] {
        assert_ne!(record.digest(Some(change)).unwrap(), original);
    }
    record.archive = None;
    assert!(record.digest(Some(pins)).is_err());
    record.manifest = Some(pins.manifest);
    assert!(record.digest(None).is_err());
    record.scope = Some(pins.scope);
    assert!(record.digest(Some(pins)).is_err());
    assert!(record.digest(None).is_ok());
}

#[test]
fn earlier_complete_reservations_retain_their_exact_hash() {
    let mut record = reservation();
    record.scope = Some([4; 32]);
    record.manifest = Some([7; 32]);
    let bytes = serde_json::to_string(&record).unwrap();
    let old = format!(
        r#"{{"operation_id":"{}","pause":"{}","applied":"{}","prior":{},"archive":{},"manifest":{},"organizations":{},"scope":{}}}"#,
        record.operation_id,
        record.pause,
        record.applied,
        serde_json::json!(vec![21u8; 32]),
        serde_json::json!(vec![48u8; 32]),
        serde_json::json!(vec![7u8; 32]),
        serde_json::json!(vec![6u8; 32]),
        serde_json::json!(vec![4u8; 32])
    );
    assert_eq!(old, bytes);
    let known: [u8; 32] = Sha256::new()
        .chain_update(b"metrilark-hours-reservation-v1\0")
        .chain_update(old)
        .finalize()
        .into();
    assert_eq!(record.digest(None).unwrap(), known);
}

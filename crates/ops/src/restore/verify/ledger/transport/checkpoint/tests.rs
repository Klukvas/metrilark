#![allow(clippy::unwrap_used)]
use super::*;
use seed::{
    ArtifactKind, Cursor, Envelope, Operation, Origin, Position, Receipt, Scope, SourceContext,
};

fn record() -> Record {
    let target = Origin {
        dataset_id: Uuid::new_v4(),
        activation_id: Uuid::new_v4(),
        epoch: 1,
    };
    let cursor = |n| Cursor {
        origin: target,
        position: Some(Position {
            txid: n,
            seq: n as i64,
        }),
    };
    let operation = Operation {
        operation_id: Uuid::new_v4(),
        target,
        scope: Scope {
            organization: seed::OrganizationScope::All,
            from_hour: "2026-01-01T10:00:00Z".parse().unwrap(),
            to_hour: "2026-01-01T11:00:00Z".parse().unwrap(),
        },
        source: SourceContext {
            cp_cursor: cursor(10),
            frozen_cut: cursor(12),
            ordinary_certificate_id: Uuid::new_v4(),
            hourly_body: None,
            prior_input_body: None,
        },
    };
    let pair = Receipt {
        receipt_id: Uuid::new_v4(),
        envelope: Envelope {
            binding: operation.binding(ArtifactKind::SeedVerification),
            cursor: cursor(12),
            row_count: 8,
            byte_count: 1358,
            sha256: [5; 32],
        },
    };
    Record {
        version: 1,
        status: operation
            .live_window_reference(cursor(12))
            .unwrap()
            .unwrap(),
        operation,
        exposure: ReceiptRef {
            id: Uuid::new_v4(),
            sha256: [4; 32],
        },
        scope: [3; 32],
        pair,
    }
}

#[test]
fn even_matching_audit_hashes_cannot_admit_an_invalid_record() {
    let original = record();
    let decode = |bytes: &[u8]| {
        LiveCheckpoint::resume(
            bytes,
            reference(bytes),
            &original.operation,
            original.exposure,
            original.status,
            original.scope,
        )
    };
    let bytes = serde_json::to_vec(&original).unwrap();
    let (data, pin) = decode(&bytes).unwrap().encode().unwrap();
    assert_eq!(pin, reference(&bytes));
    assert_eq!(data, bytes);
    assert_eq!(decode(&vec![0; LIMIT + 1]), Err(Closed::Cap));
    let mut extra = data;
    extra.push(b' ');
    assert_eq!(decode(&extra), Err(Closed::Envelope));
    for n in 0..13 {
        let mut r: Record = serde_json::from_slice(&bytes).unwrap();
        match n {
            0 => r.version += 1,
            1 => r.scope[1] ^= 1,
            2 => r.operation.source.ordinary_certificate_id = Uuid::new_v4(),
            3 => r.exposure.id = Uuid::new_v4(),
            4 => r.exposure.sha256[0] ^= 1,
            5 => r.status = Uuid::new_v4(),
            6 => r.pair.envelope.binding.kind = ArtifactKind::SeedSource,
            7 => r.pair.envelope.cursor = r.operation.source.cp_cursor,
            8 => r.pair.receipt_id = Uuid::nil(),
            9 => r.pair.envelope.row_count = 0,
            10 => r.pair.envelope.byte_count = seed::MAX_FILE_BYTES + 1,
            11 => r.pair.envelope.byte_count = r.pair.envelope.row_count - 1,
            _ => r.pair.envelope.sha256 = [0; 32],
        }
        assert!(decode(&serde_json::to_vec(&r).unwrap()).is_err());
    }
}

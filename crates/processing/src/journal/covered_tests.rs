//! The covered cut and the packet split around it.

use super::{covered_cut, is_covered, split_at_cut};
use crate::journal::read::{
    CursorPosition, HighwaterView, LoadedEvent, Origin, SnapshotMeta, TimestampState,
};
use crate::mapping::{BillClass, EnvKind, SourceClass};
use chrono::{TimeZone, Utc};
use uuid::Uuid;

fn origin(activation: u128) -> Origin {
    Origin {
        dataset_id: Uuid::from_u128(10),
        activation_id: Uuid::from_u128(activation),
        epoch: 1,
    }
}

/// Cursor rolled back to the bottom; the highwater stays at (5, 20).
fn rolled_back(high: Origin) -> SnapshotMeta {
    let at = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    SnapshotMeta {
        t_k: at,
        horizon: 1_000,
        xmax: 1_000,
        flush_lsn: "0/0".into(),
        meta: origin(11),
        cursor: CursorPosition {
            origin: origin(11),
            timestamp_state: TimestampState::Bottom,
            txid: None,
            seq: None,
            accepted_at: None,
            processed_until: None,
            registry_seq: 0,
        },
        highwater: HighwaterView {
            origin: high,
            txid: Some(5),
            seq: Some(20),
            exposure_txid: Some(5),
            exposure_seq: Some(20),
            qualified_floor_p: None,
            exposure_state: "known_clear".into(),
        },
    }
}

fn event(txid: u64, seq: i64) -> LoadedEvent {
    LoadedEvent {
        organization_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
        environment_id: Uuid::from_u128(3),
        generation: 1,
        source_class: SourceClass::PublicBrowser,
        event_id: format!("covered-{seq:012}"),
        accepted_at: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
        analytic_date: chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
        batch_index: 0,
        journal_epoch: 1,
        journal_txid: txid,
        journal_seq: seq,
        schema_version: 1,
        cleaner_version: 1,
        payload_format: 1,
        late: false,
        clock_skew: false,
        has_business_key: false,
        env_kind: EnvKind::Production,
        bill_class: BillClass::Billable,
        record_bytes: 200,
        payload: Vec::new(),
    }
}

fn seqs(events: &[LoadedEvent]) -> Vec<i64> {
    events.iter().map(|event| event.journal_seq).collect()
}

#[test]
fn a_packet_that_starts_below_the_cut_stops_at_it() {
    let snap = rolled_back(origin(11));
    assert_eq!(covered_cut(&snap), Some((5, 20)));
    let straddling = [event(4, 18), event(5, 19), event(5, 20), event(6, 21)];
    assert_eq!(seqs(split_at_cut(&snap, &straddling)), [18, 19, 20]);
    assert!(is_covered(&snap, &straddling[2]));
    assert!(!is_covered(&snap, &straddling[3]));
    // After the cut the packet is ordinary and stays whole.
    let after = [event(6, 21), event(6, 22)];
    assert_eq!(seqs(split_at_cut(&snap, &after)), [21, 22]);
    assert!(split_at_cut(&snap, &[]).is_empty());
}

#[test]
fn only_the_verified_same_branch_has_a_covered_cut() {
    // A highwater of another activation (a restored child) is no authority.
    let foreign = rolled_back(origin(12));
    assert_eq!(covered_cut(&foreign), None);
    let packet = [event(4, 18)];
    assert_eq!(seqs(split_at_cut(&foreign, &packet)), [18]);
    assert!(!is_covered(&foreign, &packet[0]));
    // Exposure cut missing or apart from the highwater position: no cut.
    let mut missing = rolled_back(origin(11));
    missing.highwater.exposure_txid = None;
    missing.highwater.exposure_seq = None;
    assert_eq!(covered_cut(&missing), None);
    let mut apart = rolled_back(origin(11));
    apart.highwater.seq = Some(19);
    assert_eq!(covered_cut(&apart), None);
}

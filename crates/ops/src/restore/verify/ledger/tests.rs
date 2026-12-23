use super::*;
use crate::restore::core::hourly_evidence::{SegmentKind, SourceSegment};
use crate::restore::core::ordinary::{ActualRow, ActualsKind};
use crate::restore::cp_restore::ledger::gap::GapKey;
use crate::restore::cp_restore::ledger::sha256;
use chrono::{Duration, TimeZone};
use metrilark_metering::archive::object_key;
use metrilark_metering::{
    HourlyRow, NotApplicable, OrganizationScope, ReconcileExclusion, VerifiedSeed,
};

const ORG: Uuid = Uuid::from_u128(1);
const PROJECT: Uuid = Uuid::from_u128(2);
const ENV: Uuid = Uuid::from_u128(3);
const OP: Uuid = Uuid::from_u128(4);
const CUT: Position = Position { txid: 100, seq: 4 };

fn at(hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, hour, 0, 0)
        .single()
        .expect("time")
}

pub(super) fn ch(hour: u32, units: i64) -> HourCount {
    HourCount {
        hour_utc: at(hour),
        organization_id: ORG,
        project_id: Some(PROJECT),
        units,
    }
}

fn sealed() -> Value {
    json!({
        "organization_id": ORG, "environment_id": ENV, "env_kind":"production",
        "source_class":"trusted_server", "bill_class":"billable", "tariff_rules_version":1,
        "hour_utc":at(10), "units":4000,
    })
}

pub(super) fn day() -> VerifiedDay {
    let day = at(10).date_naive();
    VerifiedDay {
        day,
        object_key: object_key(day),
        sha256: [8; 32],
        usage: json!([sealed()]),
        usage_rows: 1,
        adjustment_rows: 0,
    }
}

pub(super) fn example() -> LedgerSnapshot {
    let active = OriginIdentity {
        dataset_id: Uuid::from_u128(5),
        activation_id: Uuid::from_u128(6),
        epoch: 1,
    };
    let request = HourlyEvidenceRequest {
        operation_id: OP,
        dataset_id: active.dataset_id,
        activation_id: active.activation_id,
        epoch: 1,
        from_hour: at(10),
        to_hour: at(12),
        organization_scope: OrganizationScope::All,
    };
    let source = HeldSource {
        body: Some(SourceSegment {
            kind: SegmentKind::TrueHourly,
            origin: active.clone(),
            from_cut: None,
            to_cut: Some(CUT),
            from_hour: at(10),
            to_hour: at(12),
            sha256: [3; 32],
            rows: vec![HourlyRow {
                organization_id: ORG,
                project_id: PROJECT,
                env_kind: "production".into(),
                source_class: "trusted_server".into(),
                hour_utc: at(10),
                billable: 4000,
                diagnostic: 9,
            }],
        }),
        increments: vec![],
        seed_generations: 0,
    };
    let cp = ConsumerActuals {
        operation_id: OP,
        kind: ActualsKind::SeedVerification,
        scope: OrganizationScope::All,
        tombstones: BTreeMap::new(),
        rows: vec![ActualRow {
            key: GapKey {
                organization_id: ORG,
                project_id: PROJECT,
                env_kind: "production".into(),
                source_class: "trusted_server".into(),
                hour_utc: at(10),
            },
            open: 0,
            sealed: 4000,
            late: 1,
            correction: -1,
            credits: 0,
        }],
    };
    let window = WindowConsistency::NotApplicable(NotApplicable {
        restore_operation_id: OP,
        active: active.clone(),
        status_receipt_id: Uuid::from_u128(150),
        source_identity_matches: true,
        current_identity_matches: true,
        no_new_seed_operation: true,
        organization_scope: OrganizationScope::All,
    });
    let mut example = LedgerSnapshot {
        scope_pin: [0; 32],
        cp_receipt: Receipt {
            request: request.clone(),
            cut: Some(CUT),
            digest: [9; 32],
        },
        source_receipt: Receipt {
            request: request.clone(),
            cut: Some(CUT),
            digest: sha256(&[3; 32]),
        },
        request,
        required_cut: Some(CUT),
        source,
        cp,
        active,
        window,
        archive_from: at(10).date_naive(),
        archive_through: at(10).date_naive(),
        archive_digests: BTreeMap::from([(at(10).date_naive(), [8; 32])]),
        sealed_usage: vec![sealed()],
        organizations: BTreeSet::from([ORG]),
        production_environments: vec![ENV],
        exclusions: vec![],
    };
    attest(&mut example);
    example
}

pub(super) fn attest(s: &mut LedgerSnapshot) {
    s.cp_receipt.request.activation_id = s.active.activation_id;
    s.cp_receipt.request.epoch = s.active.epoch;
    s.cp_receipt.digest = super::binding::cp_digest(s).expect("cp");
    let mut receipts = Vec::new();
    for part in s.source.body.iter_mut().chain(&mut s.source.increments) {
        part.sha256 = super::segment_digest(&s.request, part);
        receipts.extend_from_slice(&part.sha256);
    }
    s.source_receipt.digest = sha256(&receipts);
    s.scope_pin = scope_digest(s);
}

fn check(snapshot: &LedgerSnapshot, clickhouse: &[HourCount]) -> Outcome {
    ledger(&LedgerEvidence {
        snapshot,
        archive: &[day()],
        clickhouse,
    })
}

#[test]
fn ledger_checks_each_hour_in_both_directions_even_for_equal_window_totals() {
    let mut snapshot = example();
    assert!(check(&snapshot, &[ch(10, 4000)]).passed());
    snapshot.cp.rows[0].key.hour_utc = at(11);
    attest(&mut snapshot);
    assert!(matches!(
        check(&snapshot, &[ch(11, 4000)]),
        Outcome::Failed {
            code: "ledger_hourly_mismatch",
            ..
        }
    ));
}

#[test]
fn ledger_requires_all_scope_exact_receipts_and_unfolded_coverage() {
    let rejects = |snapshot: LedgerSnapshot| {
        assert!(matches!(
            check(&snapshot, &[ch(10, 4000)]),
            Outcome::Unavailable { .. }
        ));
    };
    let mut s = example();
    s.cp.scope = OrganizationScope::One(ORG);
    rejects(s);
    let mut s = example();
    s.source_receipt.request.operation_id = Uuid::new_v4();
    rejects(s);
    let mut s = example();
    s.source_receipt.cut.as_mut().unwrap().txid += 1;
    rejects(s);
    let mut s = example();
    s.required_cut.as_mut().unwrap().seq += 1;
    rejects(s);
    let mut s = example();
    s.source_receipt.digest = [0; 32];
    rejects(s);
    let mut s = example();
    s.source.body.as_mut().expect("body").kind = SegmentKind::FoldedSeed;
    rejects(s);
    let mut s = example();
    s.source.body.as_mut().expect("body").to_hour = at(11);
    rejects(s);
    let mut s = example();
    s.source.body.as_mut().expect("body").rows[0].billable = -1;
    rejects(s);
    let mut s = example();
    s.cp.rows[0].open = i64::MAX;
    attest(&mut s);
    rejects(s);
    let mut s = example();
    s.source.body = None;
    rejects(s);
    let mut s = example();
    s.active.activation_id = Uuid::new_v4();
    rejects(s);
}

#[test]
fn ledger_rejects_duplicate_cp_keys_even_when_the_sum_matches() {
    let mut s = example();
    s.cp.rows[0].sealed = 2000;
    s.cp.rows.push(s.cp.rows[0].clone());
    assert!(matches!(
        check(&s, &[ch(10, 4000)]),
        Outcome::Unavailable { .. }
    ));
}

#[test]
fn ledger_checks_each_cut_against_the_journal_epoch() {
    let combined = |cut: Position| {
        let mut s = example();
        s.source.body.as_mut().expect("body").to_cut = Some(cut);
        s.required_cut = Some(cut);
        s.source_receipt.cut = Some(cut);
        s.cp_receipt.cut = Some(cut);
        attest(&mut s);
        check(&s, &[ch(10, 4000)])
    };
    let max = 1_i64 << 40;
    for seq in [1, max] {
        assert!(combined(Position { seq, ..CUT }).passed());
    }
    for cut in [
        Position { txid: 0, ..CUT },
        Position { seq: 0, ..CUT },
        Position { seq: -1, ..CUT },
        Position {
            seq: max + 1,
            ..CUT
        },
    ] {
        assert!(matches!(combined(cut), Outcome::Unavailable { .. }));
    }
    let mut s = example();
    s.source.body.as_mut().expect("body").from_cut = Some(Position { seq: 0, ..CUT });
    assert!(matches!(
        check(&s, &[ch(10, 4000)]),
        Outcome::Unavailable { .. }
    ));
    let mut s = example();
    s.required_cut.as_mut().unwrap().seq = 0;
    assert!(matches!(
        check(&s, &[ch(10, 4000)]),
        Outcome::Unavailable { .. }
    ));
}

pub(super) fn seeded() -> LedgerSnapshot {
    let mut snapshot = example();
    snapshot.active.activation_id = Uuid::from_u128(10);
    snapshot.active.epoch += 1;
    snapshot.window = WindowConsistency::VerifiedSeed(VerifiedSeed {
        operation_id: OP,
        target: snapshot.active.clone(),
        seed_receipt_id: Uuid::from_u128(7),
        input_receipt_id: Uuid::from_u128(8),
        marker_receipt_id: Uuid::from_u128(9),
        cp_snapshot_hash: [5; 32],
        cut_txid: Some(CUT.txid),
        cut_seq: Some(CUT.seq),
        organization_scope: OrganizationScope::All,
        seed_image_window_units: 4000,
        cp_seed_snapshot_plus_suffix: 4000,
    });
    snapshot.source.seed_generations = 1;
    attest(&mut snapshot);
    snapshot
}

#[test]
fn ledger_window_receipts_do_not_replace_hourly_evidence() {
    let mut snapshot = seeded();
    assert!(check(&snapshot, &[ch(10, 4000)]).passed());
    let valid = snapshot.active.clone();
    for (epoch, activation) in [
        (valid.epoch + 1, valid.activation_id),
        (valid.epoch - 1, valid.activation_id),
        (valid.epoch, snapshot.request.activation_id),
    ] {
        snapshot.active.epoch = epoch;
        snapshot.active.activation_id = activation;
        if let WindowConsistency::VerifiedSeed(seed) = &mut snapshot.window {
            seed.target = snapshot.active.clone();
        }
        attest(&mut snapshot);
        assert!(!check(&snapshot, &[ch(10, 4000)]).passed());
    }
    snapshot.active = valid;
    snapshot.active.dataset_id = Uuid::from_u128(11);
    if let WindowConsistency::VerifiedSeed(seed) = &mut snapshot.window {
        seed.target = snapshot.active.clone();
    }
    assert!(matches!(
        check(&snapshot, &[ch(10, 4000)]),
        Outcome::Unavailable { .. }
    ));
    snapshot.active.dataset_id = snapshot.request.dataset_id;
    if let WindowConsistency::VerifiedSeed(seed) = &mut snapshot.window {
        seed.target = snapshot.active.clone();
        seed.cp_seed_snapshot_plus_suffix = 3999;
    }
    assert!(matches!(
        check(&snapshot, &[ch(10, 4000)]),
        Outcome::Unavailable { .. }
    ));
    if let WindowConsistency::VerifiedSeed(seed) = &mut snapshot.window {
        seed.cp_seed_snapshot_plus_suffix = 4000;
        seed.marker_receipt_id = Uuid::nil();
    }
    assert!(!check(&snapshot, &[ch(10, 4000)]).passed());
}

#[test]
fn ledger_archive_requires_complete_days_and_identical_dimensions() {
    let snapshot = example();
    let verify = |archive: &[VerifiedDay]| {
        ledger(&LedgerEvidence {
            archive,
            snapshot: &snapshot,
            clickhouse: &[ch(10, 4000)],
        })
    };
    assert!(matches!(verify(&[]), Outcome::Unavailable { .. }));
    assert!(matches!(
        verify(&[day(), day()]),
        Outcome::Unavailable { .. }
    ));
    let mut substituted = day();
    substituted.sha256 = [7; 32];
    assert!(matches!(
        verify(&[substituted]),
        Outcome::Failed {
            code: "ledger_archive_digest_mismatch",
            ..
        }
    ));
    let mut changed = day();
    changed.usage[0]["tariff_rules_version"] = json!(2);
    assert!(matches!(
        verify(&[changed]),
        Outcome::Failed {
            code: "ledger_archive_mismatch",
            ..
        }
    ));
}

#[test]
fn ledger_counts_analytics_only_rows_and_applies_the_accounting_threshold() {
    let snapshot = example();
    assert!(check(&snapshot, &[ch(10, 3996)]).passed());
    for rows in [vec![ch(10, 3995)], vec![ch(10, 4000), ch(11, 1)], vec![]] {
        assert!(matches!(
            check(&snapshot, &rows),
            Outcome::Failed {
                code: "ledger_clickhouse_mismatch",
                ..
            }
        ));
    }
}

#[test]
fn ledger_restore_gap_excludes_only_analytics() {
    let mut snapshot = example();
    snapshot.exclusions.push(ExclusionSpan {
        organization_id: Some(ORG),
        project_id: Some(PROJECT),
        from: at(10),
        to: at(10),
        reason: ReconcileExclusion::RestoreGapVersusClickhouse,
    });
    attest(&mut snapshot);
    assert!(check(&snapshot, &[]).passed());
    snapshot.cp.rows[0].correction += 2;
    attest(&mut snapshot);
    assert!(!check(&snapshot, &[]).passed());
    snapshot.exclusions[0].reason = ReconcileExclusion::DataGap;
    attest(&mut snapshot);
    assert!(check(&snapshot, &[]).passed());
    snapshot.exclusions[0].from += Duration::hours(1);
    assert!(!check(&snapshot, &[]).passed());
}

#[test]
fn ledger_cannot_offset_server_usage_against_a_browser_count() {
    let mut snapshot = example();
    snapshot.cp.rows[0].key.source_class = "public_browser".into();
    attest(&mut snapshot);
    assert!(matches!(
        check(&snapshot, &[ch(10, 4000)]),
        Outcome::Failed {
            code: "ledger_dimensions_mismatch",
            ..
        }
    ));
}

#[test]
fn unchanged_net_cannot_hide_a_receipt_substitution() {
    let mut s = example();
    s.cp.rows[0].late += 1;
    s.cp.rows[0].correction -= 1;
    assert!(matches!(
        check(&s, &[ch(10, 4000)]),
        Outcome::Unavailable { .. }
    ));
    attest(&mut s);
    assert!(check(&s, &[ch(10, 4000)]).passed());
    s.source.body.as_mut().expect("source").rows[0].diagnostic += 1;
    assert!(matches!(
        check(&s, &[ch(10, 4000)]),
        Outcome::Unavailable { .. }
    ));
}

#[test]
fn the_worker_and_all_post_seed_increments_use_the_promoted_generation() {
    let mut s = seeded();
    let mut next = s.source.body.as_ref().unwrap().clone();
    next.origin = s.active.clone();
    next.from_cut = Some(CUT);
    next.to_cut = Some(Position {
        txid: 108,
        seq: (1_i64 << 40) + 4,
    });
    next.rows[0].billable = 30;
    s.cp_receipt.cut = next.to_cut;
    s.source_receipt.cut = next.to_cut;
    s.cp.rows[0].open = 30;
    s.source.increments.push(next);
    attest(&mut s);
    assert!(check(&s, &[ch(10, 4030)]).passed());
    s.cp_receipt.request = s.request.clone();
    assert!(!check(&s, &[ch(10, 4030)]).passed());
    s.source.increments[0].origin = s.source.body.as_ref().unwrap().origin.clone();
    attest(&mut s);
    assert!(!check(&s, &[ch(10, 4030)]).passed());
}

#[test]
fn additions_and_removals_cannot_change_the_authenticated_scope() {
    let mut s = example();
    s.exclusions.push(ExclusionSpan {
        organization_id: None,
        project_id: None,
        from: at(10),
        to: at(11),
        reason: ReconcileExclusion::LedgerGap,
    });
    assert!(!check(&s, &[]).passed());
    let mut s = example();
    let other = Uuid::new_v4();
    s.organizations.insert(other);
    attest(&mut s);
    s.organizations.remove(&other);
    assert!(!check(&s, &[ch(10, 4000)]).passed());
    let mut s = seeded();
    s.source.seed_generations = 0;
    assert!(!check(&s, &[ch(10, 4000)]).passed());
}

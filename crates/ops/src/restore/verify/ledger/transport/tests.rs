#![allow(clippy::unwrap_used)]
use super::*;
use crate::restore::core::hourly_evidence::SegmentKind;
use crate::restore::verify::ledger::{
    LedgerEvidence, ledger,
    tests::{attest, ch, day, example, seeded},
};
use metrilark_metering::restore_capture::ActualHours;

fn fixture() -> (Inventory, Option<Position>, Vec<Part>) {
    fixture_for(example())
}
fn fixture_for(s: LedgerSnapshot) -> (Inventory, Option<Position>, Vec<Part>) {
    let cut = s.cp_receipt.cut;
    let mut rows = ActualHours::new();
    for r in s.cp.rows {
        let k = r.key;
        rows.insert(
            restore_capture::HourKey {
                organization: k.organization_id,
                project: k.project_id,
                environment: k.env_kind,
                source: k.source_class,
                hour: k.hour_utc,
            },
            Totals {
                open: r.open,
                sealed: r.sealed,
                late: r.late,
                correction: r.correction,
            },
        );
    }
    let worker = Capture {
        request: s.cp_receipt.request.clone(),
        cut: cut.map(|p| (p.txid, p.seq)),
        rows,
        production: s.production_environments.into_iter().collect(),
        digest: s.cp_receipt.digest,
    };
    let parts = worker_parts(worker)
        .expect("worker")
        .chain(journal_parts(&s.request, cut, s.source, &s.window).expect("journal"))
        .collect();
    let inventory = Inventory {
        request: s.request,
        required_cut: s.required_cut,
        scope_pin: s.scope_pin,
        window: s.window,
        archive_from: s.archive_from,
        archive_through: s.archive_through,
        archive_digests: s.archive_digests,
        sealed_usage: s.sealed_usage,
        organizations: s.organizations,
        exclusions: s.exclusions,
    };
    (inventory, cut, parts)
}

fn decode(
    inventory: Inventory,
    cut: Option<Position>,
    parts: Vec<Part>,
) -> Result<LedgerSnapshot, Closed> {
    let (binding, cursor) = inventory.challenge(cut)?;
    let mut sections = Sections::default();
    for part in parts {
        sections.push(part, &binding, cursor)?;
    }
    sections.finish(inventory, cut)
}

#[test]
fn both_canonical_projections_reach_the_hourly_comparison() {
    let (inventory, cut, parts) = fixture();
    let snapshot = decode(inventory, cut, parts).expect("complete");
    assert!(
        ledger(&LedgerEvidence {
            snapshot: &snapshot,
            archive: &[day()],
            clickhouse: &[ch(10, 4000)]
        })
        .passed()
    );
}

#[test]
fn seeded_sections_use_the_parent_until_the_independently_pinned_cut() {
    let (inventory, cut, parts) = fixture_for(seeded());
    assert_eq!(
        journal_challenge(&inventory.request, &inventory.window, cut).unwrap(),
        inventory.challenge(cut).unwrap(),
    );
    assert!(decode(inventory, cut, parts).is_ok());
    for mutation in 0..7 {
        let mut s = seeded();
        let mut next = s.source.body.as_ref().unwrap().clone();
        next.origin = s.active.clone();
        next.from_cut = s.required_cut;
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
        let (mut inventory, cut, mut parts) = fixture_for(s);
        for part in &mut parts {
            match (mutation, part) {
                (1, Part::PromotedJournal { parent, .. }) => parent.activation_id = Uuid::new_v4(),
                (2, Part::PromotedJournal { boundary, .. }) => boundary.as_mut().unwrap().seq += 1,
                (3, Part::Segment { origin, .. }) if origin.epoch == 2 => origin.epoch = 1,
                _ => (),
            }
        }
        if let WindowConsistency::VerifiedSeed(seed) = &mut inventory.window {
            match mutation {
                4 => seed.cp_seed_snapshot_plus_suffix += 1,
                5 => seed.marker_receipt_id = Uuid::nil(),
                6 => seed.cut_seq = Some(inventory.required_cut.unwrap().seq + 1),
                _ => (),
            }
        }
        let decoded = decode(inventory, cut, parts);
        if mutation == 0 {
            let snapshot = decoded.unwrap();
            assert!(
                ledger(&LedgerEvidence {
                    snapshot: &snapshot,
                    archive: &[day()],
                    clickhouse: &[ch(10, 4030)]
                })
                .passed()
            );
        } else {
            assert!(decoded.is_err(), "mutation {mutation}");
        }
    }
}

#[test]
fn a_valid_wire_format_is_not_a_valid_attestation() {
    for n in 0..10 {
        let (mut inventory, mut cut, mut parts) = fixture();
        match n {
            0 => inventory.scope_pin[0] ^= 1,
            1 => inventory.required_cut.as_mut().unwrap().seq += 1,
            2 => inventory.request.operation_id = Uuid::new_v4(),
            3 => cut.as_mut().unwrap().txid += 1,
            4 => parts.retain(|p| !matches!(p, Part::Actual { .. })),
            5 => parts.retain(|p| !matches!(p, Part::Hourly { .. })),
            6 => parts.retain(|p| !matches!(p, Part::Journal { .. })),
            7 => parts.retain(|p| !matches!(p, Part::Production { .. })),
            8 => inventory.organizations.clear(),
            _ => parts.push(parts.last().expect("last").clone()),
        }
        assert!(decode(inventory, cut, parts).is_err(), "mutation {n}");
    }
}

#[tokio::test]
async fn journal_emits_only_a_complete_matching_chain() {
    use tokio::{io::AsyncReadExt, net::UnixStream};
    for stale in [false, true] {
        let s = example();
        let (socket, mut peer) = UnixStream::pair().unwrap();
        let mut cut = s.cp_receipt.cut;
        if stale {
            cut.as_mut().unwrap().txid += 1;
        }
        let mut bytes = Vec::new();
        let (sent, received) = tokio::join!(
            send_journal(socket, &s.request, cut, s.source, &s.window),
            peer.read_to_end(&mut bytes)
        );
        received.unwrap();
        if stale {
            assert!(sent.is_err());
            assert!(bytes.is_empty());
        } else {
            sent.unwrap();
            let rows = bytes
                .split_inclusive(|c| *c == b'\n')
                .map(|line| serde_json::from_slice::<seed::Record>(line).unwrap())
                .collect::<Vec<_>>();
            assert!(
                matches!(rows.first(),Some(seed::Record::VerificationPart{part}) if matches!(**part, Part::Journal{..}))
            );
            assert!(
                matches!(rows.last(),Some(seed::Record::VerificationSeal{rows: count,..}) if *count as usize == rows.len() - 1)
            );
        }
    }
}

#[test]
fn journal_refuses_relabelled_hours_and_gaps_before_publication() {
    for n in 0..4 {
        let mut s = example();
        let part = s.source.body.as_mut().expect("base");
        match n {
            0 => part.kind = SegmentKind::FoldedSeed,
            1 => part.rows[0].billable += 1,
            2 => part.from_cut = s.required_cut,
            _ => s.source.seed_generations = 1,
        }
        assert!(journal_parts(&s.request, s.required_cut, s.source, &s.window).is_err());
    }
}

#[test]
fn ten_held_hours_followed_by_thirty_retained_hours_reach_comparison() {
    use chrono::Duration;
    for change in 0..5 {
        let mut s = seeded();
        let first = s.request.from_hour;
        let split = first + Duration::hours(10);
        let end = first + Duration::hours(40);
        let middle = Position { txid: 70, seq: 2 };
        s.request.to_hour = end;
        s.cp_receipt.request.to_hour = end;
        let base = s.source.body.as_mut().unwrap();
        base.from_cut = Some(Position { txid: 50, seq: 1 });
        base.to_cut = Some(middle);
        base.to_hour = split;
        let mut tail = base.clone();
        tail.rows.clear();
        tail.from_cut = Some(middle);
        tail.to_cut = s.required_cut;
        tail.from_hour = split;
        tail.to_hour = end;
        match change {
            1 => tail.from_cut = None,
            2 => tail.from_hour += Duration::hours(1),
            3 => tail.to_hour -= Duration::hours(1),
            4 => base.rows[0].hour_utc = split,
            _ => (),
        }
        s.source.increments.push(tail);
        attest(&mut s);
        if change != 0 {
            assert!(
                journal_parts(&s.request, s.required_cut, s.source, &s.window).is_err(),
                "change {change}"
            );
            continue;
        }
        let (inv, cut, parts) = fixture_for(s);
        let snapshot = decode(inv, cut, parts).unwrap();
        assert_eq!(snapshot.source.body.as_ref().unwrap().to_hour, split);
        assert_eq!(snapshot.source.increments[0].from_hour, split);
        assert!(
            ledger(&LedgerEvidence {
                snapshot: &snapshot,
                archive: &[day()],
                clickhouse: &[ch(10, 4000)]
            })
            .passed()
        );
    }
}

/// Exercise the on-disk interchange on hosts that cannot switch UIDs.
/// Only the fixture writes a slot. The production actor is tested separately.
#[tokio::test]
async fn readback_requires_the_external_receipt_and_the_whole_durable_pair() {
    use metrilark_ingestion::{
        budget_sampler::seed::sink_actor::{
            MIN_FREE_BYTES, SinkConfig, verification::send_section,
        },
        journal_readback::{derived_uuid, hex},
    };
    use std::{
        fs,
        io::Write as _,
        os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    };
    use tokio::{io::AsyncReadExt, net::UnixStream};
    let (inv, through, mut parts) = fixture_for(seeded());
    let (binding, cursor) = inv.challenge(through).unwrap();
    let journal = parts.split_off(
        parts
            .iter()
            .position(|p| matches!(p, Part::PromotedJournal { .. }))
            .unwrap(),
    );
    let mut contents = Vec::new();
    for section in [parts, journal] {
        let (sender, mut reader) = UnixStream::pair().unwrap();
        let (sent, read) = tokio::join!(
            send_section(sender, section),
            reader.read_to_end(&mut contents)
        );
        sent.unwrap();
        read.unwrap();
    }
    let root = std::env::temp_dir().join(format!("ledger-transport-{}", Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let group = root.join(binding.target.dataset_id.to_string());
    let slot = group.join(binding.operation_id.to_string());
    for dir in [&group, &slot] {
        fs::DirBuilder::new().mode(0o700).create(dir).unwrap();
    }
    let hash = sha256(&contents);
    let expected = seed::Receipt {
        receipt_id: derived_uuid(
            "metrilark-seed-sink-receipt-v1",
            &[
                &binding.operation_id.to_string(),
                "seed_verification",
                &hex(&hash),
            ],
        ),
        envelope: seed::Envelope {
            binding,
            cursor,
            sha256: hash,
            row_count: contents.iter().filter(|b| **b == b'\n').count() as u64,
            byte_count: contents.len() as u64,
        },
    };
    let write = |extension: &str, bytes: &[u8]| {
        fs::OpenOptions::new()
            .mode(0o600)
            .create_new(true)
            .write(true)
            .open(slot.join(format!("seed_verification.{extension}")))
            .unwrap()
            .write_all(bytes)
            .unwrap();
    };
    write("reserve", &[]);
    write("receipt", &serde_json::to_vec(&expected).unwrap());
    let store = SeedStore::open(
        &SinkConfig {
            root: root.canonicalize().unwrap(),
            producer_uid: 50123,
            min_free_bytes: MIN_FREE_BYTES,
        },
        rustix::process::geteuid().as_raw(),
    )
    .unwrap();
    assert!(read_pinned(&store, &expected, fixture_for(seeded()).0).is_err());
    write("body", &contents);
    // A valid hourly pair alone never establishes the initial window.
    assert!(read_pinned(&store, &expected, fixture_for(seeded()).0).is_err());
    let unexpected = |_: Binding, _: Cursor| async { panic!("no second producer call") };
    assert_eq!(
        capture_pair(&store, &inv, through, Some(unexpected)).await,
        Err(Closed::Partial)
    );
    let WindowConsistency::VerifiedSeed(proof) = &inv.window else {
        unreachable!()
    };
    let binding = &expected.envelope.binding;
    store
        .pin_window(
            binding.operation_id,
            binding.target,
            proof.marker_receipt_id,
        )
        .unwrap();
    let mut changed = seeded();
    if let WindowConsistency::VerifiedSeed(ref mut other) = changed.window {
        other.marker_receipt_id = Uuid::new_v4();
    }
    attest(&mut changed);
    let bad = fixture_for(changed).0;
    assert_eq!(
        crate::restore::services::verification(&store, &inv, through, None)
            .await
            .unwrap(),
        expected
    );
    assert_eq!(
        capture_pair(&store, &bad, through, Some(unexpected)).await,
        Err(Closed::Conflict)
    );
    assert!(matches!(
        read_pinned(&store, &expected, bad),
        Err(Closed::Conflict)
    ));
    assert_eq!(
        capture_pair(&store, &inv, through, Some(unexpected))
            .await
            .unwrap(),
        expected
    );
    let mut false_pin = expected.clone();
    false_pin.receipt_id = Uuid::new_v4();
    assert!(read_pinned(&store, &false_pin, fixture_for(seeded()).0).is_err());
    let snapshot = read_pinned(&store, &expected, inv).unwrap();
    assert!(
        ledger(&LedgerEvidence {
            snapshot: &snapshot,
            archive: &[day()],
            clickhouse: &[ch(10, 4000)]
        })
        .passed()
    );
    contents[3] ^= 1;
    fs::write(slot.join("seed_verification.body"), contents).unwrap();
    assert!(read_pinned(&store, &expected, fixture_for(seeded()).0).is_err());
    fs::remove_dir_all(root).unwrap();
}

fn empty_origin(promote: bool, advanced: bool) -> LedgerSnapshot {
    let mut s = if promote { seeded() } else { example() };
    s.required_cut = None;
    if let WindowConsistency::VerifiedSeed(seed) = &mut s.window {
        seed.cut_seq = None;
        seed.cut_txid = None;
        seed.seed_image_window_units = 0;
        seed.cp_seed_snapshot_plus_suffix = 0;
    }
    let body = s.source.body.as_mut().unwrap();
    let mut next = body.clone();
    body.rows.clear();
    body.to_cut = None;
    if advanced {
        next.origin = s.active.clone();
        s.source.increments.push(next);
    } else {
        s.cp_receipt.cut = None;
        s.source_receipt.cut = None;
        s.cp.rows.clear();
        s.sealed_usage.clear();
    }
    attest(&mut s);
    s
}

#[test]
fn empty_origin_requires_a_bound_empty_body_before_the_first_real_increment() {
    for promote in [false, true] {
        for advanced in [true, false] {
            let (inventory, cut, parts) = fixture_for(empty_origin(promote, advanced));
            let snapshot = decode(inventory, cut, parts).unwrap();
            let mut verified = day();
            let mut analytics = Vec::new();
            if advanced {
                analytics.push(ch(10, 4000));
            } else {
                verified.usage = serde_json::json!([]);
                verified.usage_rows = 0;
            }
            assert!(
                ledger(&LedgerEvidence {
                    snapshot: &snapshot,
                    archive: &[verified],
                    clickhouse: &analytics
                })
                .passed()
            );
        }
    }
    for change in 0..5 {
        let mut s = empty_origin(true, true);
        match change {
            0 => s.source.body = None,
            1 => s.source.body.as_mut().unwrap().rows = s.source.increments[0].rows.clone(),
            2 => s.source.increments[0].to_cut = None,
            3 => {
                if let WindowConsistency::VerifiedSeed(seed) = &mut s.window {
                    seed.cut_seq = Some(1);
                }
            }
            _ => s.source.increments[0].from_cut = Some(Position { txid: 1, seq: 1 }),
        }
        attest(&mut s);
        assert!(
            journal_parts(&s.request, s.cp_receipt.cut, s.source, &s.window).is_err(),
            "change {change}"
        );
    }
}

#[test]
fn signed_seed_window_keeps_manual_corrections_separate_from_hourly_counts() {
    let mut snapshot = seeded();
    let WindowConsistency::VerifiedSeed(seed) = &mut snapshot.window else {
        unreachable!()
    };
    seed.seed_image_window_units = -1;
    seed.cp_seed_snapshot_plus_suffix = -1;
    attest(&mut snapshot);
    let (inventory, cut, parts) = fixture_for(snapshot);
    let snapshot = decode(inventory, cut, parts).expect("signed window");
    assert!(
        ledger(&LedgerEvidence {
            snapshot: &snapshot,
            archive: &[day()],
            clickhouse: &[ch(10, 4000)]
        })
        .passed()
    );
}

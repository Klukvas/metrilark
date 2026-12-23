//! Reopen the original files after applying the gap. Separate sampler
//! sessions confirm the status. The CP projection is not a journal input.
use super::*;
#[path = "process_pair.rs"]
pub(crate) mod pair;
#[path = "archive_hours.rs"]
mod selected;
use metrilark_metering::{
    CyclePools, HourCount,
    restore_capture::{self, HourKey},
};
use metrilark_metering::{HourlyEvidenceRequest, OrganizationScope, WindowConsistency};
use metrilark_ops::restore::core::hourly_evidence::{
    HeldSource, Verify15, hourly_evidence, verify15,
};
use metrilark_ops::restore::verify::ledger::{
    segment_digest,
    transport::{journal_parts, read_live_hours},
};

// Separate post-recovery phase on two disposable databases only. The
// operator never starts a billing worker as part of step nine.
async fn replay_worker(
    admin: &PgPool,
    pool: &PgPool,
    request: &HourlyEvidenceRequest,
    source: &HeldSource,
    status: &WindowConsistency,
) -> (restore_capture::Capture, restore_capture::Capture) {
    let rows = &source.body.as_ref().unwrap().rows;
    let control = login(admin, "ledger_writer").await;
    let journal =
        PgPool::connect_with((*pool.connect_options()).clone().username("ledger_journal"))
            .await
            .unwrap();
    let pools = CyclePools { journal, control };
    let initial = restore_capture::capture(&pools.control, request)
        .await
        .unwrap();
    assert_eq!(initial.cut, Some((150, 150)));
    let sum = |snapshot: &restore_capture::Capture| {
        snapshot
            .rows
            .values()
            .map(|t| t.open + t.sealed + t.late + t.correction)
            .sum::<i64>()
    };
    let extra = crate::ledger_comparison::paired();
    assert_eq!(sum(&initial), if extra { 16 } else { 12 });
    let evidence = |snapshot: &restore_capture::Capture| {
        let (txid, seq) = snapshot.cut.unwrap();
        hourly_evidence(request, Position { txid, seq }, source)
    };
    let hours = [request.from_hour];
    assert!(matches!(
        verify15(request, &evidence(&initial), status, &[], &hours),
        Verify15::Incomplete(_)
    ));
    let mut captures = Vec::new();
    for _ in 0..2 {
        pools.run_once().await.expect("ledger worker");
        let current = restore_capture::capture(&pools.control, request)
            .await
            .unwrap();
        assert_eq!(current.cut, Some((202, 202)));
        assert_eq!(sum(&current), if extra { 18 } else { 14 });
        assert_eq!(current.rows.len(), rows.len());
        let mut counts = vec![HourCount {
            hour_utc: request.from_hour,
            organization_id: id(7),
            project_id: Some(id(8)),
            units: 14,
        }];
        if extra {
            counts.push(HourCount {
                project_id: Some(id(18)),
                units: 4,
                ..counts[0]
            });
        }
        let covered = evidence(&current);
        assert_eq!(
            verify15(request, &covered, status, &counts, &hours),
            Verify15::Pass
        );
        counts[0].units -= 1;
        assert_eq!(
            verify15(request, &covered, status, &counts, &hours),
            Verify15::Mismatch {
                hours: hours.to_vec()
            }
        );
        for r in rows {
            let actual = &current.rows[&HourKey {
                organization: r.organization_id,
                project: r.project_id,
                environment: r.env_kind.clone(),
                source: r.source_class.clone(),
                hour: r.hour_utc,
            }];
            assert_eq!(
                r.billable,
                actual.open + actual.sealed + actual.late + actual.correction
            );
        }
        let mirrored: bool =
            sqlx::query_scalar("SELECT txid='202'::xid8 AND seq=202 FROM journal.ledger_position")
                .fetch_one(pool)
                .await
                .unwrap();
        assert!(mirrored);
        captures.push(current);
    }
    pools.control.close().await;
    pools.journal.close().await;
    let second = captures.pop().unwrap();
    let first = captures.pop().unwrap();
    assert_eq!(first.digest, second.digest);
    (first, second)
}

pub(super) async fn reopen(
    admin: &PgPool,
    fixture: &live::Fixture,
    files: &Files,
    op: &Operation,
    exposure: ReceiptRef,
    endpoint: Endpoint<'_>,
) {
    let pool = &fixture.pool;
    let options = (*pool.connect_options()).clone().username("budget_sampler");
    let id = op.operation_id;
    let target = op.target;
    let record = files.store().read_prearchive(id, target, exposure).unwrap();
    let pin = record.live_window.unwrap();
    assert_eq!(
        Some(pin),
        op.live_window_reference(op.source.frozen_cut).unwrap()
    );
    let status = files.store().read_live(id, target, pin).unwrap();
    assert!(status.first_generation_at(op.source.frozen_cut));
    assert!(!status.first_generation_at(op.source.cp_cursor));
    let proof = status.confirm(&options, id, target, pin).await.unwrap();
    let request = HourlyEvidenceRequest {
        operation_id: id,
        dataset_id: target.dataset_id,
        activation_id: target.activation_id,
        epoch: target.epoch,
        organization_scope: OrganizationScope::All,
        from_hour: op.scope.from_hour,
        to_hour: op.scope.to_hour,
    };
    let through = Some(Position {
        txid: 202,
        seq: 202,
    });
    let read = |key, receipt, req: &HourlyEvidenceRequest, cut, window: &WindowConsistency| {
        read_live_hours(&files.store(), op, key, receipt, req, cut, window)
    };
    let replay = || read(exposure, pin, &request, through, &proof);
    let source = replay().unwrap();
    assert_eq!(source, replay().unwrap());
    assert!(source.increments.is_empty());
    let body = source.body.as_ref().unwrap();
    if env::var(live::CASE).as_deref() == Ok("selected") {
        let Endpoint::Remote(nodes, Slot::A) = endpoint else {
            panic!("missing peers")
        };
        let cp = Failover::new(login(admin, "cp_failover").await);
        let stored = fixture.operation(id).stored;
        assert!(
            Box::pin(cp.pin_registered_archive(&stored, nodes))
                .await
                .is_err()
        );
        let captures = Box::pin(replay_worker(admin, pool, &request, &source, &proof)).await;
        assert_eq!(captures.0.cut, captures.1.cut);
        let snapshot = selected::AfterReplay {
            capture: captures.1,
            source: &source,
            window: &proof,
        };
        Box::pin(selected::run(
            admin, fixture, nodes, files, op, snapshot, exposure,
        ))
        .await;
    }
    if env::var(live::CASE).as_deref() == Ok("hourly") {
        let cp = Failover::new(login(admin, "cp_failover").await);
        let day = crate::archived_day();
        let before = metrilark_ops::restore::verify::ledger::transport::Inventory {
            request: request.clone(),
            required_cut: through,
            scope_pin: [7; 32],
            window: proof.clone(),
            archive_from: day.day,
            archive_through: day.day,
            archive_digests: BTreeMap::from([(day.day, day.sha256)]),
            sealed_usage: vec![],
            organizations: [Uuid::from_u128(7)].into_iter().collect(),
            exclusions: vec![],
        };
        assert!(
            cp.check_live_hours_on(id, Some(&pair::plan()), &before, endpoint)
                .await
                .is_err()
        );
        let captures = Box::pin(replay_worker(admin, pool, &request, &source, &proof)).await;
        assert!(cp.gap_status(id).await.is_err());
        let checked = files
            .store()
            .read_live(id, target, pin)
            .unwrap()
            .confirm(&options, id, target, pin)
            .await
            .unwrap();
        assert_eq!(proof, checked);
        Box::pin(pair::exercise(
            files, op, exposure, pin, &source, &checked, captures, admin, endpoint,
        ))
        .await;
        assert_eq!(source, replay().unwrap());
    }
    assert_eq!(body.sha256, segment_digest(&request, body));
    let extra = crate::ledger_comparison::paired();
    assert_eq!(body.rows.len(), 2 + usize::from(extra));
    // All nine browser events, including the two retained in the overlap.
    assert_eq!(
        body.rows.iter().map(|r| r.billable).sum::<i64>(),
        if extra { 18 } else { 14 }
    );
    assert_eq!(
        journal_parts(&request, through, source, &proof)
            .unwrap()
            .count(),
        4 + usize::from(extra)
    );
    let mut bad = exposure;
    bad.sha256[0] ^= 1;
    assert!(read(bad, pin, &request, through, &proof).is_err());
    assert!(read(exposure, Uuid::new_v4(), &request, through, &proof).is_err());
    for cut in [
        None,
        Some(Position {
            txid: 201,
            seq: 201,
        }),
        Some(Position {
            txid: 203,
            seq: 203,
        }),
    ] {
        assert!(read(exposure, pin, &request, cut, &proof).is_err());
    }
    for i in 0..5 {
        let mut other = request.clone();
        match i {
            0 => other.operation_id = Uuid::new_v4(),
            1 => other.activation_id = Uuid::new_v4(),
            2 => other.organization_scope = OrganizationScope::One(Uuid::new_v4()),
            3 => other.to_hour += Duration::hours(1),
            _ => other.from_hour -= Duration::hours(1),
        }
        assert!(read(exposure, pin, &other, through, &proof).is_err());
    }
    let mut stale = proof.clone();
    let WindowConsistency::NotApplicable(na) = &mut stale else {
        panic!("expected unchanged journal")
    };
    na.current_identity_matches = false;
    assert!(read(exposure, pin, &request, through, &stale).is_err());
    for name in ["seed_source.body", "seed_overlap.body", "window.body"] {
        let path = files.slot.join(name);
        let saved = files.slot.join("held-for-test");
        fs::rename(&path, &saved).unwrap();
        assert!(replay().is_err());
        fs::rename(saved, path).unwrap();
        assert!(replay().is_ok());
    }
}

use super::*;
use delivery::SendError;
use std::cell::RefCell;
use std::rc::Rc;

fn row(id: u128, projects: usize) -> Organization {
    super::super::mirror_rows::tests::organization(id, projects)
}

#[tokio::test]
async fn rejected_rows_without_any_commit_do_not_report_a_flush() {
    let mut mirror = Mirror::default();
    assert_eq!(
        mirror
            .deliver(vec![row(1, 0)], 0, |_| async {
                Err(delivery::SendError::Rejected)
            })
            .await,
        Err("organization_rejected")
    );
    assert!(mirror.confirmed.is_empty());
    // The production plan/delivery traversal must distinguish rollback-only
    // attempts from a known COMMIT which omitted this organization's window.
    let rejected = mirror
        .resolve_and_deliver(
            vec![row(1, 0)],
            0,
            |rows| std::future::ready(Ok((rows, 0))),
            |batch| {
                assert!(!batch.states.is_empty());
                std::future::ready(Err(SendError::Rejected))
            },
        )
        .await;
    assert!(rejected.is_err());
    let committed = mirror
        .resolve_and_deliver(
            vec![row(1, 0)],
            0,
            |rows| std::future::ready(Ok((rows, 0))),
            |_| std::future::ready(Ok(1)),
        )
        .await;
    assert_eq!(committed, Ok(1));
    assert!(
        mirror.confirmed.is_empty(),
        "a committed skipped row is still unconfirmed"
    );
}

#[tokio::test(start_paused = true)]
async fn unchanged_129_organization_image_adapts_timed_out_plan_read_and_heartbeats() {
    let mut mirror = Mirror::default();
    let rows: Vec<_> = (1..=129).map(|id| row(id, 0)).collect();
    mirror.acknowledge(&rows, 0);
    let reads = Rc::new(RefCell::new(Vec::new()));
    let observed = reads.clone();
    let mut heartbeats = 0;
    let result = tokio::time::timeout(
        CP_BOUND,
        mirror.resolve_and_deliver(
            rows,
            0,
            move |chunk| {
                observed.borrow_mut().push(chunk.len());
                async move {
                    if chunk.len() == 128 {
                        std::future::pending::<()>().await;
                    }
                    Ok((chunk, 0))
                }
            },
            |batch| {
                assert!(batch.states.is_empty());
                heartbeats += 1;
                std::future::ready(Ok(0))
            },
        ),
    )
    .await;
    assert_eq!(result, Ok(Ok(0)));
    assert_eq!(heartbeats, 1);
    assert_eq!(*reads.borrow(), vec![1, 128, 64, 64]);
}

#[tokio::test(start_paused = true)]
async fn slow_healthy_plan_chunks_retain_learned_size_across_outer_cancellation() {
    let mut mirror = Mirror::default();
    let rows: Vec<_> = (1..=129).map(|id| row(id, 0)).collect();
    mirror.acknowledge(&rows, 0);
    let reads = Rc::new(RefCell::new(Vec::new()));
    let mut heartbeats = 0;
    for tick in 0..2 {
        let observed = reads.clone();
        let result = tokio::time::timeout(
            CP_BOUND,
            mirror.resolve_and_deliver(
                rows.clone(),
                0,
                move |chunk| {
                    observed.borrow_mut().push((tick, chunk.len()));
                    async move {
                        let millis = match chunk.len() {
                            1 => 220,
                            128 => 1200,
                            _ => 700,
                        };
                        tokio::time::sleep(Duration::from_millis(millis)).await;
                        Ok((chunk, 0))
                    }
                },
                |batch| {
                    assert!(batch.states.is_empty());
                    heartbeats += 1;
                    std::future::ready(Ok(0))
                },
            ),
        )
        .await;
        if tick == 0 {
            assert!(result.is_err());
            assert_eq!(mirror.plan_size.get(), 64);
        } else {
            assert_eq!(result, Ok(Ok(0)));
        }
    }
    assert_eq!(heartbeats, 1);
    assert_eq!(
        *reads.borrow(),
        vec![(0, 1), (0, 128), (0, 64), (0, 64), (1, 1), (1, 64), (1, 64)]
    );
    assert_eq!(
        mirror.plan_size.get(),
        128,
        "a full successful traversal permits growth"
    );
}

#[tokio::test]
async fn overflowing_project_excludes_its_entire_org_but_delivers_healthy_neighbor() {
    let (rows, skipped) = mirror_rows::tests::overflowing_projection_fixture();
    assert_eq!(skipped, 1);
    assert_eq!(
        rows.iter()
            .map(|row| row.state.organization_id)
            .collect::<Vec<_>>(),
        vec![Uuid::from_u128(2)]
    );
    let mut mirror = Mirror::default();
    let mut attempted = Vec::new();
    assert_eq!(
        mirror
            .deliver(rows, skipped, |batch| {
                attempted.extend(batch.states.iter().map(|state| state.organization_id));
                std::future::ready(Ok(0))
            })
            .await,
        Ok(1)
    );
    assert_eq!(attempted, vec![Uuid::from_u128(2)]);
    assert_eq!(mirror.confirmed.len(), 1);
}

#[test]
fn hash_covers_full_state_and_each_project_in_any_order() {
    let original = row(1, 5_000);
    let mut reordered = original.clone();
    reordered.projects.reverse();
    assert_eq!(fingerprint(&original), fingerprint(&reordered));
    let mut changed = original.clone();
    changed.projects[2_500].prod_billable = -3;
    assert_ne!(fingerprint(&original), fingerprint(&changed));
    changed = original.clone();
    changed.state.seeded_epoch += 1;
    assert_ne!(fingerprint(&original), fingerprint(&changed));
    changed = original.clone();
    changed.state.stop_state.push("stopped".into());
    assert_ne!(fingerprint(&original), fingerprint(&changed));
    changed = original.clone();
    changed.projects.pop();
    assert_ne!(fingerprint(&original), fingerprint(&changed));
}

#[test]
fn bounded_hash_cache_overflow_forgets_every_entry_including_the_prefix() {
    let mut mirror = Mirror::default();
    for id in 0..MAX_CONFIRMED {
        mirror.acknowledge(&[row(id as u128, 0)], 0);
    }
    assert_eq!(mirror.confirmed.len(), MAX_CONFIRMED);
    mirror.acknowledge(&[row(MAX_CONFIRMED as u128, 0)], 0);
    assert!(mirror.confirmed.is_empty());
    mirror.acknowledge(&[row(1, 5_000)], 0);
    assert_eq!(mirror.confirmed.len(), 1, "project payload is not retained");
}

#[test]
fn leadership_and_journal_epoch_each_clear_confirmation() {
    let mut mirror = Mirror::default();
    mirror.record_epoch(Some(1));
    mirror.acknowledge(&[row(1, 1)], 0);
    mirror.record_epoch(Some(1));
    assert_eq!(mirror.confirmed.len(), 1);
    mirror.record_epoch(Some(2));
    assert!(mirror.confirmed.is_empty());
    mirror.acknowledge(&[row(1, 1)], 0);
    mirror.failed();
    assert!(mirror.confirmed.is_empty(), "loss clears all");
    mirror.acknowledge(&[row(1, 1)], 0);
    mirror.leadership_acquired();
    assert!(mirror.confirmed.is_empty());
}

#[test]
fn window_change_and_missing_plan_defer_only_affected_org_without_old_limits() {
    let old = row(1, 1);
    let healthy = row(2, 1);
    let inactive = row(3, 0);
    let plans = BTreeMap::from([
        (
            old.state.organization_id,
            Some(Plan {
                window: Some(old.state.window_start + chrono::Duration::hours(1)),
                limits: None,
            }),
        ),
        (
            healthy.state.organization_id,
            Some(Plan {
                window: Some(healthy.state.window_start),
                limits: None,
            }),
        ),
        (inactive.state.organization_id, None),
    ]);
    for _ in 0..2 {
        let mut rows = vec![old.clone(), healthy.clone(), inactive.clone(), row(4, 0)];
        assert_eq!(resolve_rows(&mut rows, &plans), 3);
        assert_eq!(
            rows,
            vec![healthy.clone()],
            "closed window is never retried next cycle"
        );
    }
}

#[tokio::test]
async fn unchanged_snapshot_sends_only_empty_heartbeat_but_deferred_and_oversized_do_not() {
    let original = row(1, 2);
    let mut mirror = Mirror::default();
    let calls = Rc::new(RefCell::new(Vec::new()));
    let call = calls.clone();
    mirror
        .deliver(vec![original.clone()], 0, move |batch| {
            call.borrow_mut()
                .push((batch.states.len(), batch.projects.len()));
            async { Ok(0) }
        })
        .await
        .unwrap();
    let call = calls.clone();
    mirror
        .deliver(vec![original], 0, move |batch| {
            call.borrow_mut()
                .push((batch.states.len(), batch.projects.len()));
            async { Ok(0) }
        })
        .await
        .unwrap();
    assert_eq!(*calls.borrow(), vec![(1, 2), (0, 0)]);
    for (rows, skipped, expected) in [
        (Vec::new(), 1, "plan_window"),
        (
            vec![row(2, mirror_rows::MAX_PROJECTS + 1)],
            0,
            "organization_oversize",
        ),
    ] {
        assert_eq!(
            mirror
                .deliver(rows, skipped, |_| async { panic!("false heartbeat") })
                .await,
            Err(expected)
        );
    }
}

#[tokio::test]
async fn failure_and_unknown_commit_preinvalidate_only_participants_preserving_other_commits() {
    let mut mirror = Mirror::default();
    let original = row(1, 1);
    let other = row(2, 1);
    mirror.acknowledge(&[original.clone(), other.clone()], 0);
    let mut changed = original.clone();
    changed.projects[0].prod_billable += 1;
    assert_eq!(
        mirror
            .deliver(vec![changed], 0, |_| async { Err(SendError::Database) })
            .await,
        Err("database")
    );
    assert!(!mirror.confirmed.contains_key(&key(&original)));
    assert!(mirror.confirmed.contains_key(&key(&other)));
}

#[tokio::test(start_paused = true)]
async fn cancellation_during_unknown_commit_never_leaves_old_confirmation() {
    let mut mirror = Mirror::default();
    let original = row(1, 1);
    mirror.acknowledge(std::slice::from_ref(&original), 0);
    let mut changed = original.clone();
    changed.projects[0].prod_billable += 1;
    let result = tokio::time::timeout(
        CP_BOUND,
        mirror.deliver(vec![changed], 0, |_| async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            Ok(0)
        }),
    )
    .await;
    assert!(result.is_err());
    assert!(!mirror.confirmed.contains_key(&key(&original)));
    let expected = &original.projects;
    mirror
        .deliver(vec![original.clone()], 0, |batch| async move {
            assert_eq!(
                batch.states.len(),
                1,
                "reverted image must resend, never heartbeat"
            );
            assert_eq!(
                &batch.projects, expected,
                "full payload is resent after unknown COMMIT"
            );
            Ok(0)
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn bulk_rejection_and_partial_skip_isolate_orgs_and_confirm_only_zero_skips() {
    for rejected in [true, false] {
        let mut mirror = Mirror::default();
        let result = mirror
            .deliver(
                vec![row(1, 0), row(2, 0), row(3, 0)],
                0,
                move |batch| async move {
                    if batch.states.len() > 1
                        || batch.states[0].organization_id == Uuid::from_u128(2)
                    {
                        if rejected {
                            Err(SendError::Rejected)
                        } else {
                            Ok(1)
                        }
                    } else {
                        Ok(0)
                    }
                },
            )
            .await
            .unwrap();
        assert_eq!(result, 1);
        assert_eq!(mirror.confirmed.len(), 2);
        assert!(!mirror.confirmed.contains_key(&key(&row(2, 0))));
    }
}

#[tokio::test(start_paused = true)]
async fn rotating_singleton_reaches_healthy_org_when_same_large_failed_batch_uses_budget() {
    let mut mirror = Mirror::default();
    let rows = vec![row(1, 0), row(2, 0), row(3, 0), row(4, 0)];
    let healthy = key(&rows[3]);
    let leading = Rc::new(RefCell::new(Vec::new()));
    for _ in 0..4 {
        let seen = leading.clone();
        let snapshot = mirror.rotate_snapshot(rows.clone());
        let result = tokio::time::timeout(
            CP_BOUND,
            mirror.deliver(snapshot, 0, move |batch| {
                let seen = seen.clone();
                async move {
                    if batch.states.len() == 1 {
                        let id = batch.states[0].organization_id.as_u128();
                        seen.borrow_mut().push(id);
                        if id == 4 {
                            return Ok(0);
                        }
                        return Err(SendError::Rejected);
                    }
                    // Every round the unchanged bulk request fails too late to isolate.
                    tokio::time::sleep(Duration::from_millis(1_900)).await;
                    Err(SendError::Database)
                }
            }),
        )
        .await;
        assert!(
            result.is_ok(),
            "failure consumes most of the two-second total"
        );
        if mirror.confirmed.contains_key(&healthy) {
            break;
        }
    }
    let leading = leading.borrow();
    assert_eq!(leading.first(), Some(&1));
    assert!((1..=4).all(|id| leading.contains(&id)));
    assert!(mirror.confirmed.contains_key(&healthy));
}

#[tokio::test]
async fn healthy_org_is_sent_even_when_another_is_oversized() {
    let mut mirror = Mirror::default();
    assert_eq!(
        mirror
            .deliver(
                vec![row(1, mirror_rows::MAX_PROJECTS + 1), row(2, 1)],
                0,
                |batch| async move {
                    assert_eq!(batch.states.len(), 1);
                    assert_eq!(batch.projects.len(), 1);
                    Ok(0)
                }
            )
            .await,
        Err("organization_oversize")
    );
    assert_eq!(mirror.confirmed.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn known_prefix_commit_survives_timeout_of_the_following_call() {
    let mut mirror = Mirror::default();
    let rows = vec![row(1, 0), row(2, 0), row(3, 0)];
    let first = key(&rows[0]);
    let result = tokio::time::timeout(
        CP_BOUND,
        mirror.deliver(rows, 0, |batch| async move {
            if batch.states.len() > 1 {
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            Ok(0)
        }),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(mirror.confirmed.len(), 1);
    assert!(mirror.confirmed.contains_key(&first));
}

#[tokio::test(start_paused = true)]
async fn full_snapshot_rotation_reaches_dirty_org_between_alternating_dirty_neighbors() {
    let mut mirror = Mirror::default();
    let mut rows = vec![row(1, 1), row(2, 1), row(3, 1)];
    mirror.acknowledge(&[rows[0].clone(), rows[2].clone()], 0);
    let target = key(&rows[1]);
    let committed = Rc::new(RefCell::new(Vec::new()));
    let plans = rows
        .iter()
        .map(|row| {
            (
                row.state.organization_id,
                Some(Plan {
                    window: Some(row.state.window_start),
                    limits: None,
                }),
            )
        })
        .collect();
    for cycle in 0..rows.len() {
        // A changes on even cycles, C on odd cycles. B remains dirty every
        // cycle; filtering first would select A, C, A indefinitely.
        let neighbor = if cycle % 2 == 0 { 0 } else { 2 };
        rows[neighbor].projects[0].prod_billable += 1;
        rows[1].projects[0].prod_billable += 1;
        let mut snapshot = mirror.rotate_snapshot(rows.clone());
        assert_eq!(resolve_rows(&mut snapshot, &plans), 0);
        let first_call = Rc::new(std::cell::Cell::new(true));
        let observed = committed.clone();
        let result = tokio::time::timeout(
            CP_BOUND,
            mirror.deliver(snapshot, 0, move |batch| {
                let first_call = first_call.clone();
                let observed = observed.clone();
                async move {
                    if !first_call.replace(false) {
                        tokio::time::sleep(CP_BOUND + Duration::from_secs(1)).await;
                    }
                    assert_eq!(batch.states.len(), 1, "leading singleton fits the budget");
                    observed
                        .borrow_mut()
                        .push(batch.states[0].organization_id.as_u128());
                    Ok(0)
                }
            }),
        )
        .await;
        assert!(
            result.is_err(),
            "only one RPC fits each cycle's total budget"
        );
        if mirror.confirmed.contains_key(&target) {
            assert_eq!(*committed.borrow(), vec![1, 2]);
            return;
        }
    }
    panic!("B starved across a complete rotation of the stable snapshot");
}

mod batch_limits;
mod metrics;

#[tokio::test(start_paused = true)]
async fn bulk_omissions_are_counted_before_a_singleton_retry_times_out() {
    let recorded = metrics::Skipped::default();
    let _local = ::metrics::set_default_local_recorder(&recorded);
    let mut mirror = Mirror::default();
    let first_call = Rc::new(std::cell::Cell::new(true));
    let result = tokio::time::timeout(
        CP_BOUND,
        mirror.deliver(vec![row(1, 0), row(2, 0), row(3, 0)], 0, move |batch| {
            let first_call = first_call.clone();
            async move {
                if first_call.replace(false) {
                    return Ok(0);
                }
                if batch.states.len() > 1 {
                    return Ok(1);
                }
                tokio::time::sleep(CP_BOUND + Duration::from_secs(1)).await;
                Ok(0)
            }
        }),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(
        recorded.total(),
        1,
        "known bulk skip survives retry timeout without a round-end recount"
    );
    assert_eq!(
        mirror.confirmed.len(),
        1,
        "only the leading known COMMIT is confirmed"
    );
}

#[tokio::test(start_paused = true)]
async fn plan_reads_are_bounded_and_prefix_commit_survives_later_read_timeout() {
    let mut mirror = Mirror::default();
    let reads = Rc::new(RefCell::new(Vec::new()));
    let observed = reads.clone();
    let first = row(1, 0);
    let result = tokio::time::timeout(
        CP_BOUND,
        mirror.resolve_and_deliver(
            (1..=260).map(|id| row(id, 0)).collect(),
            0,
            move |chunk| {
                let observed = observed.clone();
                async move {
                    observed.borrow_mut().push(chunk.len());
                    if chunk.len() > 1 {
                        tokio::time::sleep(CP_BOUND + Duration::from_secs(1)).await;
                    }
                    Ok((chunk, 0))
                }
            },
            |_| async { Ok(0) },
        ),
    )
    .await;
    assert!(result.is_err());
    let reads = reads.borrow();
    assert_eq!(&reads[..2], &[1, 128]);
    assert!(reads[1..].windows(2).all(|pair| pair[1] == pair[0] / 2));
    assert_eq!(mirror.confirmed.len(), 1);
    assert!(mirror.confirmed.contains_key(&key(&first)));
}

#[tokio::test(start_paused = true)]
async fn plan_read_rotation_reaches_healthy_organization_behind_a_slow_plan() {
    let mut mirror = Mirror::default();
    let rows: Vec<_> = (1..=4).map(|id| row(id, 0)).collect();
    let target = key(&rows[3]);
    let leading = Rc::new(RefCell::new(Vec::new()));
    for _ in 0..rows.len() {
        let snapshot = mirror.rotate_snapshot(rows.clone());
        let seen = leading.clone();
        let _ = tokio::time::timeout(
            CP_BOUND,
            mirror.resolve_and_deliver(
                snapshot,
                0,
                move |chunk| {
                    let seen = seen.clone();
                    async move {
                        if chunk.len() == 1 {
                            seen.borrow_mut()
                                .push(chunk[0].state.organization_id.as_u128());
                        }
                        if chunk
                            .iter()
                            .any(|row| row.state.organization_id == Uuid::from_u128(2))
                        {
                            tokio::time::sleep(CP_BOUND + Duration::from_secs(1)).await;
                        }
                        Ok((chunk, 0))
                    }
                },
                |_| async { Ok(0) },
            ),
        )
        .await;
        if mirror.confirmed.contains_key(&target) {
            break;
        }
    }
    let leading = leading.borrow();
    assert_eq!(leading.first(), Some(&1));
    assert!((1..=4).all(|id| leading.contains(&id)));
    assert!(mirror.confirmed.contains_key(&target));
}

#[tokio::test]
async fn every_plan_chunk_is_read_before_empty_heartbeat_and_partial_image_suppresses_it() {
    for initial_skips in [0, 1] {
        let mut mirror = Mirror::default();
        let rows: Vec<_> = (1..=260).map(|id| row(id, 0)).collect();
        mirror.acknowledge(&rows, 0);
        let reads = Rc::new(RefCell::new(Vec::new()));
        let observed = reads.clone();
        let sent = Rc::new(RefCell::new(0));
        let calls = sent.clone();
        let result = mirror
            .resolve_and_deliver(
                rows,
                initial_skips,
                move |chunk| {
                    observed.borrow_mut().push(chunk.len());
                    async { Ok((chunk, 0)) }
                },
                move |batch| {
                    *calls.borrow_mut() += 1;
                    assert!(batch.states.is_empty());
                    assert_eq!(reads.borrow().iter().sum::<usize>(), 260);
                    async { Ok(0) }
                },
            )
            .await;
        if initial_skips == 0 {
            assert_eq!(result, Ok(0));
            assert_eq!(*sent.borrow(), 1);
        } else {
            assert_eq!(result, Err("plan_window"));
            assert_eq!(*sent.borrow(), 0);
        }
    }
}

#[tokio::test]
async fn oversized_chunk_does_not_prevent_a_later_healthy_chunk() {
    let mut mirror = Mirror::default();
    let result = mirror
        .resolve_and_deliver(
            vec![row(1, mirror_rows::MAX_PROJECTS + 1), row(2, 1)],
            0,
            |chunk| async { Ok((chunk, 0)) },
            |batch| async move {
                assert_eq!(batch.states[0].organization_id, Uuid::from_u128(2));
                Ok(0)
            },
        )
        .await;
    assert_eq!(result, Err("organization_oversize"));
    assert!(mirror.confirmed.contains_key(&key(&row(2, 1))));
}

#[tokio::test]
async fn rotated_plan_chunks_share_one_leading_singleton_and_preserve_partial_delivery() {
    let mut mirror = Mirror::default();
    let sends = Rc::new(RefCell::new(Vec::new()));
    let observed = sends.clone();
    let result = mirror
        .resolve_and_deliver(
            (1..=260).map(|id| row(id, 0)).collect(),
            2,
            |chunk| async { Ok((chunk, 0)) },
            move |batch| {
                observed.borrow_mut().push(batch.states.len());
                async { Ok(0) }
            },
        )
        .await;
    assert_eq!(
        result,
        Ok(2),
        "missing neighbors do not suppress healthy writes"
    );
    assert_eq!(*sends.borrow(), vec![1, 128, 128, 3]);
    assert_eq!(mirror.confirmed.len(), 260);
}

#[test]
fn mirror_is_due_once_per_period_and_again_after_leadership() {
    let mut mirror = Mirror::default();
    let now = Instant::now();
    assert!(mirror.due(now), "a new leader publishes on its first tick");
    mirror.attempted = Some(now);
    assert!(!mirror.due(now + EVERY - std::time::Duration::from_millis(1)));
    assert!(mirror.due(now + EVERY));
    mirror.leadership_acquired();
    assert!(mirror.due(now));
}

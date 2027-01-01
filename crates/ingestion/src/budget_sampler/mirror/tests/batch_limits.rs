//! Nobody is lost at the batch limit: organizations beyond one call go in the
//! next call of the same cycle, or in the next cycle when the bound expires.
use super::*;
use mirror_rows::{MAX_PROJECTS, MAX_STATES};

type Calls = Rc<RefCell<Vec<Vec<u128>>>>;

fn rows(count: usize, projects: usize) -> Vec<Organization> {
    (0..count as u128).map(|id| row(id, projects)).collect()
}

/// Checks one call against both limits and the whole-organization rule, then
/// records the organization ids it carried.
fn record(calls: &Calls, batch: &Batch, per_org: usize) {
    assert!(batch.states.len() <= MAX_STATES, "states over the limit");
    assert!(
        batch.projects.len() <= MAX_PROJECTS,
        "projects over the limit"
    );
    assert_eq!(
        batch.projects.len(),
        batch.states.len() * per_org,
        "an organization is never split across calls"
    );
    assert!(batch.projects.iter().all(|p| {
        batch
            .states
            .iter()
            .any(|s| s.organization_id == p.organization_id)
    }));
    calls.borrow_mut().push(
        batch
            .states
            .iter()
            .map(|s| s.organization_id.as_u128())
            .collect(),
    );
}

fn sent_ids(calls: &Calls) -> Vec<u128> {
    let mut ids: Vec<_> = calls.borrow().iter().flatten().copied().collect();
    ids.sort_unstable();
    ids
}

#[tokio::test]
async fn organizations_beyond_the_state_limit_go_in_the_next_calls_and_none_is_lost() {
    let count = 2 * MAX_STATES + 1;
    let mut mirror = Mirror::default();
    let calls = Calls::default();
    let seen = calls.clone();
    let result = mirror
        .deliver(rows(count, 0), 0, move |batch| {
            record(&seen, &batch, 0);
            async { Ok(0) }
        })
        .await;
    assert_eq!(result, Ok(0));
    assert_eq!(
        sent_ids(&calls),
        (0..count as u128).collect::<Vec<_>>(),
        "each organization lands in exactly one call"
    );
    assert!(calls.borrow().len() >= 3);
    assert_eq!(mirror.confirmed.len(), count);
}

#[tokio::test]
async fn project_pressure_across_plan_chunks_splits_calls_and_confirms_everyone() {
    // 300 x 200 projects: plan chunks 1, 128, 128, 43; a 128-org chunk carries
    // 25 600 projects, i.e. eleven calls of at most 12 organizations.
    let count = 300;
    let mut mirror = Mirror::default();
    let calls = Calls::default();
    let seen = calls.clone();
    let result = mirror
        .resolve_and_deliver(
            rows(count, 200),
            0,
            |chunk| async { Ok((chunk, 0)) },
            move |batch| {
                record(&seen, &batch, 200);
                async { Ok(0) }
            },
        )
        .await;
    assert_eq!(result, Ok(0));
    assert_eq!(sent_ids(&calls), (0..count as u128).collect::<Vec<_>>());
    assert!(calls.borrow().len() >= count * 200 / MAX_PROJECTS);
    assert_eq!(mirror.confirmed.len(), count);
}

#[tokio::test(start_paused = true)]
async fn remainder_after_a_mid_cycle_timeout_is_sent_next_cycle_then_only_heartbeat() {
    let snapshot = rows(40, 200);
    let mut mirror = Mirror::default();
    // Cycle 1: calls 1 (leading singleton) and 2 (12 orgs) commit; call 3 is
    // still running when the two-second bound expires.
    let calls = Calls::default();
    let seen = calls.clone();
    let number = Rc::new(std::cell::Cell::new(0));
    let result = tokio::time::timeout(
        CP_BOUND,
        mirror.resolve_and_deliver(
            snapshot.clone(),
            0,
            |chunk| async { Ok((chunk, 0)) },
            move |batch| {
                number.set(number.get() + 1);
                let slow = number.get() == 3;
                if !slow {
                    record(&seen, &batch, 200);
                }
                async move {
                    if slow {
                        tokio::time::sleep(CP_BOUND + Duration::from_secs(1)).await;
                    }
                    Ok(0)
                }
            },
        ),
    )
    .await;
    assert!(result.is_err(), "the bound expired mid-cycle");
    let committed = sent_ids(&calls);
    assert_eq!(committed.len(), 13);
    assert_eq!(mirror.confirmed.len(), committed.len());
    assert!(
        committed
            .iter()
            .all(|id| mirror.confirmed.contains_key(&key(&row(*id, 200))))
    );

    // Cycle 2: exactly the unconfirmed remainder, nothing already committed.
    let calls = Calls::default();
    let seen = calls.clone();
    let result = mirror
        .resolve_and_deliver(
            snapshot.clone(),
            0,
            |chunk| async { Ok((chunk, 0)) },
            move |batch| {
                record(&seen, &batch, 200);
                async { Ok(0) }
            },
        )
        .await;
    assert_eq!(result, Ok(0));
    let remainder = sent_ids(&calls);
    assert_eq!(
        remainder,
        (0..40u128)
            .filter(|id| !committed.contains(id))
            .collect::<Vec<_>>()
    );
    assert_eq!(mirror.confirmed.len(), 40);

    // Cycle 3: the whole image is confirmed, so only the empty heartbeat.
    let calls = Calls::default();
    let seen = calls.clone();
    let result = mirror
        .resolve_and_deliver(
            snapshot,
            0,
            |chunk| async { Ok((chunk, 0)) },
            move |batch| {
                record(&seen, &batch, 200);
                async { Ok(0) }
            },
        )
        .await;
    assert_eq!(result, Ok(0));
    assert_eq!(*calls.borrow(), vec![Vec::<u128>::new()]);
}

#[tokio::test]
async fn a_function_with_a_smaller_limit_refuses_bulk_calls_and_per_org_retries_deliver_all() {
    // Simulates a function that accepts only half of the service limit (22023
    // above it): bulk calls are refused, one call per organization succeeds.
    for (count, per_org) in [(MAX_STATES + 1, 0), (40, 200)] {
        let mut mirror = Mirror::default();
        let calls = Calls::default();
        let seen = calls.clone();
        let refusals = Rc::new(std::cell::Cell::new(0));
        let refused_calls = refusals.clone();
        let result = mirror
            .deliver(rows(count, per_org), 0, move |batch| {
                let refused =
                    batch.states.len() > MAX_STATES / 2 || batch.projects.len() > MAX_PROJECTS / 2;
                if refused {
                    refused_calls.set(refused_calls.get() + 1);
                } else {
                    record(&seen, &batch, per_org);
                }
                async move {
                    if refused {
                        Err(SendError::Rejected)
                    } else {
                        Ok(0)
                    }
                }
            })
            .await;
        assert_eq!(result, Ok(0), "{count} x {per_org}");
        assert!(refusals.get() > 0, "the bulk call was refused");
        assert_eq!(sent_ids(&calls), (0..count as u128).collect::<Vec<_>>());
        assert_eq!(mirror.confirmed.len(), count);
    }
}

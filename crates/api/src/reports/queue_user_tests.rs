//! The per-user gate of the report queue (SEC-11): one user across many
//! organizations. `admit` in other tests uses a fresh user, so these tests
//! name the user with `admit_as`. They run on a paused clock: the shared
//! deadline is a virtual 80 ms, so waits cost no wall time and `advance`
//! decides exactly when a waiter is parked.

use super::*;

/// How long a test lets a spawned waiter run into its wait, well inside the budget.
const SETTLE: Duration = Duration::from_millis(20);

/// One executing report of `user` in each of `count` new organizations.
async fn hold_across_orgs(
    queue: &ReportQueue,
    user: Uuid,
    count: usize,
    heavy: bool,
) -> Vec<ReportPermit> {
    let mut held = Vec::with_capacity(count);
    for _ in 0..count {
        let permit = queue
            .admit_as(Uuid::new_v4(), user, heavy)
            .await
            .expect("within the user cap");
        held.push(permit);
    }
    held
}

/// Runs `admit_as` on its own task and lets it park on its first wait.
async fn parked_waiter(
    queue: &ReportQueue,
    org: Uuid,
    user: Uuid,
    heavy: bool,
) -> tokio::task::JoinHandle<Result<ReportPermit, ReportQueueReject>> {
    let queue = queue.clone();
    let waiter = tokio::spawn(async move { queue.admit_as(org, user, heavy).await });
    tokio::time::advance(SETTLE).await;
    assert!(!waiter.is_finished(), "the waiter is parked on a gate");
    waiter
}

async fn abort(waiter: tokio::task::JoinHandle<Result<ReportPermit, ReportQueueReject>>) {
    waiter.abort();
    let _ = waiter.await;
}

#[tokio::test(start_paused = true)]
async fn one_user_across_orgs_is_capped_below_service() {
    let q = ReportQueue::new();
    let user = Uuid::new_v4();
    let _held = hold_across_orgs(&q, user, EXECUTING_PER_USER, false).await;
    assert_eq!(
        q.service_available_for_test(),
        EXECUTING_SERVICE - EXECUTING_PER_USER
    );

    // A seventh report in a seventh organization is refused by the user gate.
    let err = q
        .admit_as(Uuid::new_v4(), user, false)
        .await
        .expect_err("user cap across organizations");
    assert_eq!(err.scope, RejectScope::User);
    assert_eq!(err.retry_after_secs(), RETRY_AFTER_SECS);
    assert_eq!(
        q.service_available_for_test(),
        EXECUTING_SERVICE - EXECUTING_PER_USER,
        "a refused request holds no service permit"
    );

    // Everyone else still has service slots.
    assert!(
        q.admit_as(Uuid::new_v4(), Uuid::new_v4(), false)
            .await
            .is_ok()
    );
}

#[tokio::test(start_paused = true)]
async fn user_heavy_cap_leaves_heavy_slots_for_others() {
    let q = ReportQueue::new();
    let user = Uuid::new_v4();
    let _held = hold_across_orgs(&q, user, HEAVY_RAW_PER_USER, true).await;
    assert_eq!(
        q.heavy_raw_available_for_test(),
        HEAVY_RAW_SERVICE - HEAVY_RAW_PER_USER
    );

    let err = q
        .admit_as(Uuid::new_v4(), user, true)
        .await
        .expect_err("third heavy report of one user");
    assert_eq!(err.scope, RejectScope::User);
    assert_eq!(
        q.heavy_raw_available_for_test(),
        HEAVY_RAW_SERVICE - HEAVY_RAW_PER_USER
    );

    // The same user's light reports and another user's heavy reports pass.
    assert!(q.admit_as(Uuid::new_v4(), user, false).await.is_ok());
    let _other = hold_across_orgs(&q, Uuid::new_v4(), HEAVY_RAW_PER_USER, true).await;
    assert_eq!(q.heavy_raw_available_for_test(), 0);
}

#[tokio::test(start_paused = true)]
async fn user_cap_waits_and_admits_when_own_report_finishes() {
    let q = ReportQueue::new();
    let user = Uuid::new_v4();
    let mut held = hold_across_orgs(&q, user, EXECUTING_PER_USER, false).await;

    let waiter = parked_waiter(&q, Uuid::new_v4(), user, false).await;
    drop(held.pop());
    let admitted = waiter.await.expect("waiter task");
    assert!(admitted.is_ok(), "admitted within the shared deadline");
}

#[tokio::test(start_paused = true)]
async fn user_wait_holds_no_organization_executing_slot() {
    let q = ReportQueue::new();
    let user = Uuid::new_v4();
    let org = Uuid::new_v4();
    let _held = hold_across_orgs(&q, user, EXECUTING_PER_USER, false).await;

    // Three requests of the busy user park in organization `org`; the
    // organization's members still get all its executing slots.
    let mut parked = Vec::new();
    for _ in 0..EXECUTING_PER_ORG {
        parked.push(parked_waiter(&q, org, user, false).await);
    }
    for _ in 0..EXECUTING_PER_ORG {
        q.admit_as(org, Uuid::new_v4(), false)
            .await
            .expect("members of the organization are not held by the busy user");
    }
    for waiter in parked {
        abort(waiter).await;
    }
}

#[tokio::test(start_paused = true)]
async fn cancelled_user_executing_wait_releases_the_org_admission() {
    let q = ReportQueue::new();
    let user = Uuid::new_v4();
    let org = Uuid::new_v4();
    let _held = hold_across_orgs(&q, user, EXECUTING_PER_USER, false).await;

    abort(parked_waiter(&q, org, user, true).await).await;

    // Parked on the user gate it held only an org admission; it is back.
    let all = q
        .reserve_admitted_for_test(org, EXECUTING_PER_ORG + QUEUED_PER_ORG)
        .await;
    assert_eq!(all.len(), EXECUTING_PER_ORG + QUEUED_PER_ORG);
    assert_eq!(q.heavy_raw_available_for_test(), HEAVY_RAW_SERVICE);
    assert_eq!(
        q.service_available_for_test(),
        EXECUTING_SERVICE - EXECUTING_PER_USER
    );
}

#[tokio::test(start_paused = true)]
async fn cancelled_user_heavy_wait_releases_the_user_executing_slot() {
    let q = ReportQueue::new();
    let user = Uuid::new_v4();
    let _heavy = hold_across_orgs(&q, user, HEAVY_RAW_PER_USER, true).await;

    // Holds a user executing slot while it waits for a user heavy slot.
    abort(parked_waiter(&q, Uuid::new_v4(), user, true).await).await;

    // Every remaining executing slot of the user is free again.
    let _rest = hold_across_orgs(&q, user, EXECUTING_PER_USER - HEAVY_RAW_PER_USER, false).await;
    assert_eq!(
        q.heavy_raw_available_for_test(),
        HEAVY_RAW_SERVICE - HEAVY_RAW_PER_USER
    );
    assert_eq!(q.service_available_for_test(), EXECUTING_SERVICE - 6);
}

#[tokio::test(start_paused = true)]
async fn cancelled_org_executing_wait_releases_the_user_permits() {
    let q = ReportQueue::new();
    let user = Uuid::new_v4();
    let org = Uuid::new_v4();
    let mut full_org = Vec::new();
    for _ in 0..EXECUTING_PER_ORG {
        full_org.push(q.admit_as(org, Uuid::new_v4(), false).await.expect("fill"));
    }

    // Holds a user executing and a user heavy slot while it waits on the org.
    abort(parked_waiter(&q, org, user, true).await).await;

    let _all = hold_across_orgs(&q, user, HEAVY_RAW_PER_USER, true).await;
    let _rest = hold_across_orgs(&q, user, EXECUTING_PER_USER - HEAVY_RAW_PER_USER, false).await;
    assert_eq!(
        q.service_available_for_test(),
        EXECUTING_SERVICE - EXECUTING_PER_ORG - EXECUTING_PER_USER
    );
    drop(full_org);
}

#[tokio::test(start_paused = true)]
async fn idle_user_gate_is_evicted() {
    let q = ReportQueue::new();
    let first = Uuid::new_v4();
    {
        let _permit = q
            .admit_as(Uuid::new_v4(), first, false)
            .await
            .expect("first");
        assert_eq!(q.user_gate_count_for_test().await, 1);
    }
    let _second = q
        .admit_as(Uuid::new_v4(), Uuid::new_v4(), false)
        .await
        .expect("second");
    assert_eq!(
        q.user_gate_count_for_test().await,
        1,
        "an idle user gate is not retained after the next eviction pass"
    );
}

#[tokio::test(start_paused = true)]
async fn busy_user_gate_is_not_evicted() {
    let q = ReportQueue::new();
    let busy = Uuid::new_v4();
    let _held = hold_across_orgs(&q, busy, EXECUTING_PER_USER, false).await;

    // Another user arriving runs the eviction pass; the busy gate must stay,
    // or a fresh gate would double the cap.
    let _other = q
        .admit_as(Uuid::new_v4(), Uuid::new_v4(), false)
        .await
        .expect("other user");
    assert_eq!(q.user_gate_count_for_test().await, 2);
    let err = q
        .admit_as(Uuid::new_v4(), busy, false)
        .await
        .expect_err("the busy user is still capped");
    assert_eq!(err.scope, RejectScope::User);
}

#[tokio::test(start_paused = true)]
async fn user_gate_with_heavy_permits_is_not_evicted() {
    let q = ReportQueue::new();
    let busy = Uuid::new_v4();
    let _held = hold_across_orgs(&q, busy, HEAVY_RAW_PER_USER, true).await;

    let _other = q
        .admit_as(Uuid::new_v4(), Uuid::new_v4(), false)
        .await
        .expect("other user");
    assert_eq!(q.user_gate_count_for_test().await, 2);
    let err = q
        .admit_as(Uuid::new_v4(), busy, true)
        .await
        .expect_err("the heavy cap of the busy user still holds");
    assert_eq!(err.scope, RejectScope::User);
}

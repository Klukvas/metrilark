mod more;
use super::bucket::Limit;
use super::*;
use crate::{http::EntitlementState, journal::EnvKind};
use std::time::Duration;
#[test]
fn every_nominal_bucket_scales_rate_and_capacity_and_refills() {
    let now = Instant::now();
    for (actual, rate, capacity) in [
        (nominal::IP_REQUEST, 50, 500),
        (nominal::IP_EVENTS, 50, 1500),
        (nominal::PROJECT_PAID, 100, 12000),
        (nominal::PROJECT_TRIAL, 20, 2400),
        (nominal::ORGANIZATION_PAID, 200, 12000),
        (nominal::ORGANIZATION_TRIAL, 20, 2400),
        (nominal::KEY_SHARE, 15, 900),
        (nominal::STAGING, 10, 600),
        (nominal::ORGANIZATION_STAGING, 20, 1200),
        (nominal::DIAGNOSTIC, 1, 60),
        (nominal::DIAGNOSTIC_HOUR, 200, 200),
        (nominal::OVERFLOW, 200, 2000),
        (nominal::GLOBAL, 600, 600),
    ] {
        assert_eq!((actual.rate, actual.capacity), (rate, capacity));
        let limit = actual.limit(Some(2));
        assert!((limit.rate - f64::from(rate) * 0.55).abs() < 1e-8);
        assert!((limit.capacity - f64::from(capacity) * 0.55).abs() < 1e-8);
        let bucket = Bucket::new(limit, now).debit(limit.capacity.floor() as usize);
        assert!(!bucket.accepts(1));
        assert!(
            bucket
                .resized(limit, now + Duration::from_secs(2))
                .accepts(1)
        );
    }
}
#[test]
fn resizing_preserves_debt_and_refills_at_previous_rate() {
    let now = Instant::now();
    let two = Limit::scaled(100, 12000, Some(2));
    let one = Limit::scaled(100, 12000, Some(1));
    let bucket = Bucket::new(two, now).debit(6000);
    let expanded = bucket.resized(one, now);
    assert_eq!(expanded.debt, 6000.0);
    let shrunk = expanded.resized(two, now + Duration::from_secs(1));
    assert_eq!(shrunk.debt, 5890.0);
    assert_eq!(
        Limit::scaled(50, 500, None).capacity,
        Limit::scaled(50, 500, Some(2)).capacity
    );
    assert_eq!(
        Limit::scaled(50, 500, Some(0)).capacity,
        Limit::scaled(50, 500, Some(1)).capacity
    );
}
#[test]
fn retry_waits_for_the_entire_batch_and_clamps() {
    let now = Instant::now();
    let bucket = Bucket::new(
        Limit {
            rate: 10.0,
            capacity: 100.0,
            scale: 1.0,
        },
        now,
    )
    .debit(100);
    assert_eq!(bucket.retry(21), 3);
    assert_eq!(bucket.retry(1), 1);
    assert_eq!(bucket.retry(10000), 60);
}
#[test]
fn governor_global_preserves_debt_across_resize_and_failure() {
    let now = Instant::now();
    let bucket = Bucket::new(Limit::scaled(600, 600, Some(2)), now);
    let bucket = global::check(&bucket, 300, Some(2), now).unwrap();
    assert!(global::check(&bucket, 31, Some(2), now).is_none());
    let bucket = global::check(&bucket, 300, Some(1), now).unwrap();
    assert!(global::check(&bucket, 1, Some(2), now).is_none());
    assert!(global::check(&bucket, 1, Some(2), now + Duration::from_secs(2)).is_some());
}
pub(crate) fn snapshot(
    n_live: u64,
    permille: u64,
    previous: Option<&AdmissionSnapshot>,
) -> AdmissionSnapshot {
    use crate::journal_pg::{BudgetSnapshot, GlobalBudget, OrganizationBudget};
    let organization = Uuid::from_u128(1);
    let bytes = crate::budget_sampler::limits().organization_key_bytes;
    let budget = BudgetSnapshot {
        global: GlobalBudget {
            unprocessed_bytes: 0,
            side_pool_bytes: 0,
            key_bytes: 0,
            free_bytes: u64::MAX,
            mode: crate::budget_sampler::Mode::Synchronous,
            n_live,
            horizon_lag_ms: 0,
        },
        organizations: HashMap::from([(
            organization,
            OrganizationBudget {
                key_bytes: (u128::from(bytes) * u128::from(permille)).div_ceil(1000) as u64,
                ..Default::default()
            },
        )]),
        quota: HashMap::new(),
        counted: None,
        quota_epoch_ready: true,
        written_at: chrono::Utc::now(),
        server_age_ms: 0,
    };
    AdmissionSnapshot::update(
        std::sync::Arc::new(budget),
        previous.map_or(&Default::default(), |snapshot| {
            snapshot.limited_organizations.as_ref()
        }),
        Instant::now(),
    )
}
fn tenant() -> Resolved {
    crate::http::tests::support::resolved(crate::SourceClass::TrustedServer)
}
fn ip(index: u8) -> Option<IpAddr> {
    Some(IpAddr::V4(std::net::Ipv4Addr::new(192, 0, index, 1)))
}
fn assert_scope(result: Result<(), EventRefusal>, scope: Scope) {
    assert!(
        matches!(result, Err(EventRefusal::Rate(Refusal { scope: actual, .. })) if actual == scope),
        "{result:?}"
    );
}
#[tokio::test(start_paused = true)]
async fn all_local_buckets_and_global_are_atomic_on_failure_and_quota_stop() {
    let limits = RateLimits::default();
    let tenant = tenant();
    let snapshot = snapshot(2, 0, None);
    assert!(
        limits
            .events(&tenant, ip(1), 300, false, Some(&snapshot))
            .is_ok()
    );
    let before = limits.0.lock().unwrap().buckets.clone();
    assert!(matches!(
        limits.events(&tenant, ip(1), 31, false, Some(&snapshot)),
        Err(EventRefusal::Global)
    ));
    let state = limits.0.lock().unwrap();
    assert_eq!(state.global.debt, 300.0);
    for (key, bucket) in before {
        assert_eq!(state.buckets[&key].debt, bucket.debt);
    }
    drop(state);
    assert!(
        limits
            .events_if(&tenant, ip(1), 20, false, Some(&snapshot), false)
            .is_ok()
    );
    assert_eq!(limits.0.lock().unwrap().global.debt, 300.0);
    assert!(
        limits
            .events(&tenant, ip(1), 30, false, Some(&snapshot))
            .is_ok()
    );
}
#[tokio::test(start_paused = true)]
async fn organization_hysteresis_is_published_for_idle_tenants_and_keeps_debt() {
    let limits = RateLimits::default();
    let tenant = tenant();
    let eighty = snapshot(2, 800, None);
    let seventy_five = snapshot(2, 750, Some(&eighty));
    assert!(
        limits
            .events(&tenant, ip(1), 300, false, Some(&seventy_five))
            .is_ok()
    );
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_scope(
        limits.events(&tenant, ip(2), 300, false, Some(&seventy_five)),
        Scope::Organization,
    );
    let seventy = snapshot(2, 700, Some(&seventy_five));
    assert!(
        seventy
            .limited_organizations
            .contains(&tenant.tenant.organization_id)
    );
    let below = snapshot(2, 699, Some(&seventy));
    assert!(below.limited_organizations.is_empty());
    assert!(
        limits
            .events(&tenant, ip(2), 300, false, Some(&below))
            .is_ok()
    );
    assert!(
        limits
            .0
            .lock()
            .unwrap()
            .buckets
            .contains_key(&Key::Project(tenant.tenant.project_id))
    );
}
#[tokio::test(start_paused = true)]
async fn rate_transitions_refill_dormant_buckets_piecewise_even_after_refusal() {
    let limits = RateLimits::default();
    let tenant = tenant();
    let one = snapshot(1, 0, None);
    let two = snapshot(2, 0, None);
    assert!(limits.request(ip(1), Some(&one)).is_ok());
    for _ in 1..550 {
        limits.request(ip(1), Some(&one)).unwrap();
    }
    tokio::time::advance(Duration::from_secs(1)).await;
    limits.request(ip(2), Some(&two)).unwrap();
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(limits.request(ip(1), Some(&two)).is_ok());
    {
        let mut state = limits.0.lock().unwrap();
        let integral = state.scale.integral;
        let (_, bucket) = state
            .prefixes
            .get(ip(1), None, Instant::now(), integral)
            .unwrap();
        assert!((bucket.debt - 248.5).abs() < 1e-8, "{}", bucket.debt);
    }
    let four = snapshot(4, 0, None);
    assert!(limits.request(ip(1), Some(&four)).is_err());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(limits.request(ip(1), Some(&four)).is_ok());
    let mut state = limits.0.lock().unwrap();
    let integral = state.scale.integral;
    let (_, bucket) = state
        .prefixes
        .get(ip(1), None, Instant::now(), integral)
        .unwrap();
    assert!((bucket.debt - 124.75).abs() < 1e-8);
    drop(state);
    assert!(
        limits
            .events_if(&tenant, ip(1), 1, false, Some(&four), false)
            .is_ok()
    );
}
#[tokio::test(start_paused = true)]
async fn diagnostic_burst_rolling_hour_and_exact_expiry_retry() {
    let limits = RateLimits::default();
    let tenant = tenant();
    let mut cut = snapshot(2, 0, None);
    assert!(limits.events(&tenant, ip(1), 33, true, Some(&cut)).is_ok());
    assert_scope(
        limits.events(&tenant, ip(1), 1, true, Some(&cut)),
        Scope::Project,
    );
    for _ in 0..2 {
        tokio::time::advance(Duration::from_secs(60)).await;
        cut = snapshot(2, 0, Some(&cut));
        limits.events(&tenant, ip(1), 33, true, Some(&cut)).unwrap();
    }
    tokio::time::advance(Duration::from_secs(60)).await;
    cut = snapshot(2, 0, Some(&cut));
    limits.events(&tenant, ip(1), 11, true, Some(&cut)).unwrap();
    tokio::time::advance(Duration::from_secs(3417)).await;
    cut = snapshot(2, 0, Some(&cut));
    let result = limits.events(&tenant, ip(1), 1, true, Some(&cut));
    assert!(matches!(
        result,
        Err(EventRefusal::Rate(Refusal {
            scope: Scope::Project,
            retry_after: 3
        }))
    ));
    tokio::time::advance(Duration::from_secs(3)).await;
    assert!(limits.events(&tenant, ip(1), 1, true, Some(&cut)).is_ok());
}
#[test]
fn warning_count_resets_on_decrease_and_missing_org() {
    let high = snapshot(2, 500, None);
    assert_eq!(key_share_alert_count(&high.budget), 1);
    let low = snapshot(2, 499, None);
    assert_eq!(key_share_alert_count(&low.budget), 0);
    let mut missing = low.budget.as_ref().clone();
    missing.organizations.clear();
    assert_eq!(key_share_alert_count(&missing), 0);
}
#[tokio::test(start_paused = true)]
async fn every_tenant_scope_enforces_capacity_and_replenishes() {
    for (key, scope, diagnostic) in [
        (Key::Project(Uuid::from_u128(2)), Scope::Project, false),
        (
            Key::Organization(Uuid::from_u128(1)),
            Scope::Organization,
            false,
        ),
        (Key::Staging(Uuid::from_u128(3)), Scope::Environment, false),
        (
            Key::OrganizationStaging(Uuid::from_u128(1)),
            Scope::Environment,
            false,
        ),
        (Key::Diagnostic(Uuid::from_u128(2)), Scope::Project, true),
    ] {
        let limits = RateLimits::default();
        let mut tenant = tenant();
        tenant.tenant.env_kind = EnvKind::Staging;
        let snapshot = snapshot(2, 0, None);
        let (.., limit, _) = specifications(&tenant, diagnostic, false, Some(2))
            .into_iter()
            .find(|(candidate, _, _)| *candidate == key)
            .unwrap();
        let now = Instant::now();
        limits.0.lock().unwrap().buckets.insert(
            key,
            Bucket::new(limit, now).debit(limit.capacity.floor() as usize),
        );
        assert_scope(
            limits.events(&tenant, ip(1), 1, diagnostic, Some(&snapshot)),
            scope,
        );
        assert_eq!(limits.0.lock().unwrap().global.debt, 0.0);
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(
            limits
                .events(&tenant, ip(1), 1, diagnostic, Some(&snapshot))
                .is_ok()
        );
    }
}
#[tokio::test(start_paused = true)]
async fn prefix_and_overflow_capacity_cannot_be_bypassed() {
    let limits = RateLimits::new(1);
    for _ in 0..275 {
        limits.request(ip(1), None).unwrap();
    }
    assert_eq!(
        limits.request(ip(1), None).unwrap_err().scope,
        Scope::IpPrefix
    );
    for index in 0..1100 {
        limits.request(ip(2 + (index % 200) as u8), None).unwrap();
    }
    assert!(limits.request(ip(250), None).is_err());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(limits.request(ip(250), None).is_ok());
    assert!(limits.0.lock().unwrap().prefixes.cache_size_for_test() <= 1);
}
#[tokio::test(start_paused = true)]
async fn concurrent_batches_cannot_partially_charge_the_loser() {
    // Global can admit both batches; the staging bucket can admit only one.
    // Repeat the native-thread contention to catch a split preview/debit lock.
    for _ in 0..128 {
        let limits = std::sync::Arc::new(RateLimits::default());
        let snapshot = snapshot(2, 0, None);
        let mut tenant = tenant();
        tenant.tenant.env_kind = EnvKind::Staging;
        let staging = Key::Staging(tenant.tenant.environment_id);
        limits.0.lock().unwrap().buckets.insert(
            staging,
            Bucket::new(nominal::STAGING.limit(Some(2)), Instant::now()).debit(230),
        );
        let start = std::sync::Arc::new(std::sync::Barrier::new(3));
        let mut tasks = Vec::new();
        for _ in 0..2 {
            let limits = limits.clone();
            let snapshot = snapshot.clone();
            let tenant = tenant.clone();
            let start = start.clone();
            let runtime = tokio::runtime::Handle::current();
            tasks.push(std::thread::spawn(move || {
                let _entered = runtime.enter();
                start.wait();
                limits.events(&tenant, ip(1), 100, false, Some(&snapshot))
            }));
        }
        start.wait();
        let accepted = tasks
            .into_iter()
            .map(|task| usize::from(task.join().unwrap().is_ok()))
            .sum::<usize>();
        assert_eq!(accepted, 1);
        let state = limits.0.lock().unwrap();
        assert_eq!(state.global.debt, 100.0);
        assert_eq!(state.buckets[&staging].debt, 330.0);
        assert!(
            state
                .buckets
                .iter()
                .all(|(key, bucket)| *key == staging || bucket.debt == 100.0)
        );
    }
}
#[tokio::test(start_paused = true)]
async fn global_ceiling_below_one_event_admits_one_and_keeps_its_debt() {
    let limits = RateLimits::default();
    let tenant = tenant();
    // 600 x 1.1 / 1000 = 0.66 events per second and of capacity.
    let snapshot = snapshot(1000, 0, None);
    assert!(nominal::GLOBAL.limit(Some(1000)).capacity < 1.0);
    assert!(
        limits
            .events(&tenant, ip(1), 1, false, Some(&snapshot))
            .is_ok()
    );
    assert!(matches!(
        limits.events(&tenant, ip(2), 1, false, Some(&snapshot)),
        Err(EventRefusal::Global)
    ));
    // A refused batch must not shrink the debt to 0.66: one event refills
    // only after 1 / 0.66 = 1.52 s.
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(matches!(
        limits.events(&tenant, ip(3), 1, false, Some(&snapshot)),
        Err(EventRefusal::Global)
    ));
    tokio::time::advance(Duration::from_millis(600)).await;
    assert!(
        limits
            .events(&tenant, ip(4), 1, false, Some(&snapshot))
            .is_ok()
    );
}

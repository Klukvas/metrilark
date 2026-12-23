use super::*;
#[tokio::test(start_paused = true)]
async fn expired_cut_cannot_charge_even_an_empty_batch_and_boundary_stays_fresh() {
    let limits = RateLimits::default();
    let tenant = tenant();
    let cut = snapshot(2, 0, None);
    tokio::time::advance(Duration::from_secs(30)).await;
    limits
        .events(&tenant, ip(1), 330, false, Some(&cut))
        .unwrap();
    tokio::time::advance(Duration::from_millis(1)).await;
    for count in [0, 100] {
        assert!(matches!(
            limits.events(&tenant, ip(2), count, false, Some(&cut)),
            Err(EventRefusal::Snapshot)
        ));
    }
    tokio::time::advance(Duration::from_secs(1)).await;
    let fresh = snapshot(2, 0, None);
    limits
        .events(&tenant, ip(2), 330, false, Some(&fresh))
        .unwrap();
}
#[tokio::test(start_paused = true)]
async fn expired_cut_yields_to_a_published_successor_instead_of_refusing() {
    let limits = RateLimits::default();
    let tenant = tenant();
    let old = snapshot(2, 0, None);
    tokio::time::advance(Duration::from_secs(31)).await;
    let successor = snapshot(2, 0, Some(&old));
    limits.observe_snapshot(&successor);
    assert!(
        matches!(
            limits.events_current(&tenant, ip(1), 1, false, Some(&old), true),
            Ok(false)
        ),
        "the caller must recheck the fresh successor, not answer 503"
    );
    assert!(matches!(
        limits.events_current(&tenant, ip(1), 1, false, Some(&successor), true),
        Ok(true)
    ));
}
#[tokio::test(start_paused = true)]
async fn simultaneous_live_count_and_share_change_preserves_debt_until_final_capacity() {
    let limits = RateLimits::default();
    let tenant = tenant();
    let high = snapshot(1, 800, None);
    limits
        .events(&tenant, ip(1), 450, false, Some(&high))
        .unwrap();
    tokio::time::advance(Duration::from_secs(2)).await;
    limits
        .events(&tenant, ip(1), 483, false, Some(&high))
        .unwrap();
    // Limited capacity 990 carries debt 900. One publication changes both
    // N_live 1 -> 2 and the organization capacity to the paid limit 6600.
    let low = snapshot(2, 699, Some(&high));
    limits.observe_snapshot(&low);
    for index in 1..=25 {
        tokio::time::advance(Duration::from_secs(1)).await;
        let mut project = tenant.clone();
        project.tenant.project_id = Uuid::from_u128(100 + u128::from(index));
        limits
            .events(&project, ip(index + 2), 330, false, Some(&low))
            .unwrap();
    }
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(matches!(
        limits.events(&tenant, ip(100), 330, false, Some(&low)),
        Err(EventRefusal::Rate(Refusal {
            scope: Scope::Organization,
            retry_after: 1
        }))
    ));
    tokio::time::advance(Duration::from_millis(200)).await;
    limits
        .events(&tenant, ip(100), 330, false, Some(&low))
        .unwrap();
}
#[tokio::test(start_paused = true)]
async fn dormant_organization_uses_limited_rate_until_seventy_percent_clears() {
    for trial in [false, true] {
        let limits = RateLimits::default();
        let mut tenant = tenant();
        if trial {
            tenant.plan.state = EntitlementState::Trial {
                trial_eligible: true,
            };
        }
        let normal = snapshot(2, 0, None);
        limits
            .events(&tenant, ip(1), 300, false, Some(&normal))
            .unwrap();
        let high = snapshot(2, 800, None);
        tokio::time::advance(Duration::from_secs(1)).await;
        limits.request(ip(2), Some(&high)).unwrap();
        tokio::time::advance(Duration::from_secs(1)).await;
        let low = snapshot(2, 699, Some(&high));
        limits.request(ip(2), Some(&low)).unwrap();
        let state = limits.0.lock().unwrap();
        let bucket = &state.buckets[&Key::Organization(tenant.tenant.organization_id)];
        let base = if trial { 20.0 } else { 200.0 };
        assert!((bucket.debt - (300.0 - base * 0.55 - 15.0 * 0.55)).abs() < 1e-8);
        assert_eq!(bucket.limit.rate, base * 0.55);
    }
}
#[tokio::test(start_paused = true)]
async fn full_key_share_keeps_sixty_second_refusal_without_charge() {
    let limits = RateLimits::default();
    let snapshot = snapshot(2, 1000, None);
    assert!(matches!(
        limits.events(&tenant(), ip(1), 1, false, Some(&snapshot)),
        Err(EventRefusal::Rate(Refusal {
            scope: Scope::Organization,
            retry_after: 60
        }))
    ));
    assert_eq!(limits.0.lock().unwrap().global.debt, 0.0);
}
#[test]
fn actual_warning_gauge_returns_to_zero() {
    let log = crate::http::tests::recorder::CounterLog::default();
    let _guard = metrics::set_default_local_recorder(&log);
    observe_key_shares(&snapshot(2, 500, None));
    assert_eq!(
        log.gauge("ingest_organizations_key_share_warning"),
        Some(1.0)
    );
    observe_key_shares(&snapshot(2, 499, None));
    assert_eq!(
        log.gauge("ingest_organizations_key_share_warning"),
        Some(0.0)
    );
}
#[tokio::test(start_paused = true)]
async fn warning_freshness_uses_remaining_cut_lifetime_on_late_observation() {
    let log = crate::http::tests::recorder::CounterLog::default();
    let _guard = metrics::set_default_local_recorder(&log);
    let mut budget = (*snapshot(2, 500, None).budget).clone();
    budget.server_age_ms = 12_000;
    let cut = AdmissionSnapshot::update(
        std::sync::Arc::new(budget),
        &Default::default(),
        Instant::now(),
    );
    for (elapsed, remaining) in [(5, 13.0), (14, -1.0)] {
        tokio::time::advance(Duration::from_secs(elapsed)).await;
        let before = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
        observe_key_shares(&cut);
        let after = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
        let expiry = log
            .gauge("ingest_key_share_snapshot_valid_until_timestamp_seconds")
            .unwrap();
        assert!(expiry >= before + remaining - 0.002);
        assert!(expiry <= after + remaining + 0.002);
    }
}
#[test]
fn trial_paid_internal_project_and_org_nominals_are_exact() {
    for state in [
        EntitlementState::Paid,
        EntitlementState::Internal,
        EntitlementState::Trial {
            trial_eligible: true,
        },
    ] {
        let mut tenant = tenant();
        tenant.plan.state = state;
        let specs = specifications(&tenant, false, false, Some(1));
        let trial = matches!(state, EntitlementState::Trial { .. });
        assert_eq!(
            specs[0].1.rate,
            if trial { 22.0 } else { 110.00000000000001 }
        );
        assert_eq!(
            specs[1].1.rate,
            if trial { 22.0 } else { 220.00000000000003 }
        );
        assert!((specs[0].1.capacity - if trial { 2640.0 } else { 13200.0 }).abs() < 1e-8);
    }
}
#[tokio::test(start_paused = true)]
async fn old_cut_cannot_clear_a_new_full_share_or_change_live_count() {
    let limits = RateLimits::default();
    let old = snapshot(1, 750, None);
    let full = snapshot(2, 1000, Some(&old));
    limits.request(ip(1), Some(&full)).unwrap();
    assert!(matches!(
        limits.events(&tenant(), ip(1), 1, false, Some(&old)),
        Err(EventRefusal::Rate(Refusal {
            scope: Scope::Organization,
            retry_after: 60
        }))
    ));
    assert_eq!(limits.0.lock().unwrap().scale.n_live, Some(2));
    assert_eq!(limits.0.lock().unwrap().global.debt, 0.0);
}
#[tokio::test(start_paused = true)]
async fn a_dormant_bucket_uses_unknown_live_count_after_snapshot_expiry() {
    let limits = RateLimits::default();
    let tenant = tenant();
    let first = snapshot(1, 0, None);
    limits
        .events_if(&tenant, ip(1), 1, false, Some(&first), false)
        .unwrap();
    {
        let mut state = limits.0.lock().unwrap();
        let bucket = state
            .buckets
            .get_mut(&Key::Project(tenant.tenant.project_id))
            .unwrap();
        *bucket = bucket.debit(13200);
    }
    tokio::time::advance(Duration::from_secs(100)).await;
    let next = snapshot(4, 0, None);
    assert!(
        limits
            .events(&tenant, ip(1), 100, false, Some(&next))
            .is_ok()
    );
    let state = limits.0.lock().unwrap();
    assert!((state.buckets[&Key::Project(tenant.tenant.project_id)].debt - 2850.0).abs() < 1e-8);
}
#[tokio::test(start_paused = true)]
async fn published_policy_cannot_be_replaced_by_an_old_owned_reader_cut() {
    let limits = RateLimits::default();
    let old = snapshot(1, 0, None);
    limits.request(ip(1), Some(&old)).unwrap();
    tokio::time::advance(Duration::from_secs(2)).await;
    let published = snapshot(2, 1000, Some(&old));
    limits.observe_snapshot(&published);
    assert!(matches!(
        limits.events(&tenant(), ip(1), 1, false, Some(&old)),
        Err(EventRefusal::Rate(Refusal {
            scope: Scope::Organization,
            retry_after: 60
        }))
    ));
    assert_eq!(limits.0.lock().unwrap().scale.n_live, Some(2));
}
#[tokio::test(start_paused = true)]
async fn multiple_publications_integrate_live_count_without_request_observers() {
    let limits = RateLimits::default();
    let tenant = tenant();
    let first = snapshot(1, 0, None);
    limits
        .events_if(&tenant, ip(1), 1, false, Some(&first), false)
        .unwrap();
    {
        let mut state = limits.0.lock().unwrap();
        let bucket = state
            .buckets
            .get_mut(&Key::Project(tenant.tenant.project_id))
            .unwrap();
        *bucket = bucket.debit(13200);
    }
    tokio::time::advance(Duration::from_secs(10)).await;
    let second = snapshot(2, 0, Some(&first));
    limits.observe_snapshot(&second);
    tokio::time::advance(Duration::from_secs(10)).await;
    let third = snapshot(4, 0, Some(&second));
    limits.observe_snapshot(&third);
    tokio::time::advance(Duration::from_secs(10)).await;
    assert!(
        limits
            .events(&tenant, ip(1), 100, false, Some(&third))
            .is_ok()
    );
    let state = limits.0.lock().unwrap();
    assert!((state.buckets[&Key::Project(tenant.tenant.project_id)].debt - 3125.0).abs() < 1e-8);
}
#[tokio::test(start_paused = true)]
async fn every_intermediate_hysteresis_publication_updates_an_idle_bucket() {
    let limits = RateLimits::default();
    let tenant = tenant();
    let first = snapshot(2, 0, None);
    limits
        .events_if(&tenant, ip(1), 1, false, Some(&first), false)
        .unwrap();
    {
        let mut state = limits.0.lock().unwrap();
        let bucket = state
            .buckets
            .get_mut(&Key::Organization(tenant.tenant.organization_id))
            .unwrap();
        *bucket = bucket.debit(1000);
    }
    tokio::time::advance(Duration::from_secs(2)).await;
    let high = snapshot(2, 800, Some(&first));
    limits.observe_snapshot(&high);
    tokio::time::advance(Duration::from_secs(2)).await;
    let low = snapshot(2, 699, Some(&high));
    limits.observe_snapshot(&low);
    tokio::time::advance(Duration::from_secs(2)).await;
    let below_trigger = snapshot(2, 750, Some(&low));
    limits.observe_snapshot(&below_trigger);
    let state = limits.0.lock().unwrap();
    let bucket = &state.buckets[&Key::Organization(tenant.tenant.organization_id)];
    let bucket = bucket.at_integral(bucket.limit, Instant::now(), state.scale.integral);
    assert!((bucket.debt - 258.5).abs() < 1e-8);
    assert_eq!(bucket.limit.rate, 110.00000000000001);
}
#[tokio::test(start_paused = true)]
async fn missing_publication_starts_unknown_scaling_before_the_old_expiry() {
    let limits = RateLimits::default();
    let tenant = tenant();
    let first = snapshot(1, 0, None);
    limits
        .events_if(&tenant, ip(1), 1, false, Some(&first), false)
        .unwrap();
    {
        let mut state = limits.0.lock().unwrap();
        let bucket = state
            .buckets
            .get_mut(&Key::Project(tenant.tenant.project_id))
            .unwrap();
        *bucket = bucket.debit(13200);
    }
    tokio::time::advance(Duration::from_secs(2)).await;
    limits.invalidate_snapshot(next_revision());
    tokio::time::advance(Duration::from_secs(18)).await;
    let next = snapshot(4, 0, None);
    limits.observe_snapshot(&next);
    assert_scope(
        limits.events(&tenant, ip(1), 100, false, Some(&first)),
        Scope::Project,
    );
    let state = limits.0.lock().unwrap();
    assert!((state.buckets[&Key::Project(tenant.tenant.project_id)].debt - 3300.0).abs() < 1e-8);
    assert_eq!(state.scale.n_live, Some(4));
}
#[tokio::test(start_paused = true)]
async fn old_unversioned_ip_observation_cannot_replace_a_new_publication() {
    for (n_live, used, allowed) in [(4, 138, false), (1, 275, true)] {
        let limits = RateLimits::default();
        let old_observation = None;
        for _ in 0..used {
            limits.request(ip(1), None).unwrap();
        }
        let published = snapshot(n_live, 0, None);
        limits.observe_snapshot(&published);
        // The 0a caller captured None before publication, then obtained the
        // rate mutex after it. Only a versioned invalidation may replace N.
        assert_eq!(
            limits.request(ip(1), old_observation).is_ok(),
            allowed,
            "N_live={n_live}"
        );
        assert_eq!(limits.0.lock().unwrap().scale.n_live, Some(n_live));
    }
}
#[tokio::test(start_paused = true)]
async fn quota_refusal_skips_exhausted_global_but_still_checks_local_buckets() {
    for staging in [false, true] {
        let limits = RateLimits::default();
        let mut tenant = tenant();
        if staging {
            tenant.tenant.env_kind = EnvKind::Staging;
        }
        let cut = snapshot(2, 0, None);
        limits
            .events(&tenant, ip(1), 330, false, Some(&cut))
            .unwrap();
        let result = limits.events_if(&tenant, ip(1), 1, false, Some(&cut), false);
        if staging {
            assert_scope(result, Scope::Environment);
        } else {
            assert!(result.is_ok(), "{result:?}");
        }
        let mut state = limits.0.lock().unwrap();
        assert_eq!(state.global.debt, 330.0);
        assert!(state.buckets.values().all(|bucket| bucket.debt == 330.0));
        let integral = state.scale.integral;
        let (_, prefix) = state
            .prefixes
            .get(
                ip(1),
                Some(tenant.tenant.environment_id),
                Instant::now(),
                integral,
            )
            .unwrap();
        assert_eq!(prefix.debt, 330.0);
    }
}

#[test]
fn shrinking_capacity_clamps_carried_debt_before_expanding_again() {
    let now = Instant::now();
    let paid = nominal::ORGANIZATION_PAID.limit(Some(2));
    let limited = nominal::KEY_SHARE.limit(Some(2));
    let bucket = Bucket::new(paid, now).debit(6600);
    let clamped = bucket.at_integral(limited, now, 0.0);
    assert!((clamped.debt - 495.0).abs() < 1e-8, "{}", clamped.debt);
    assert!((bucket.resized(limited, now).debt - 495.0).abs() < 1e-8);
    assert!((clamped.at_integral(paid, now, 0.0).debt - 495.0).abs() < 1e-8);
}
#[tokio::test(start_paused = true)]
async fn full_key_share_outranks_an_exhausted_project_bucket() {
    let limits = RateLimits::default();
    let tenant = tenant();
    let cut = snapshot(2, 0, None);
    limits
        .events_if(&tenant, ip(1), 1, false, Some(&cut), false)
        .unwrap();
    {
        let mut state = limits.0.lock().unwrap();
        let bucket = state
            .buckets
            .get_mut(&Key::Project(tenant.tenant.project_id))
            .unwrap();
        *bucket = bucket.debit(bucket.limit.capacity as usize);
    }
    let full = snapshot(2, 1000, Some(&cut));
    assert!(matches!(
        limits.events(&tenant, ip(1), 100, false, Some(&full)),
        Err(EventRefusal::Rate(Refusal {
            scope: Scope::Organization,
            retry_after: 60
        }))
    ));
    assert_eq!(limits.0.lock().unwrap().global.debt, 0.0);
}

#[tokio::test(start_paused = true)]
async fn paid_trial_and_live_count_changes_clamp_without_restoring_old_debt() {
    let limits = RateLimits::default();
    let mut tenant = tenant();
    let cut = snapshot(2, 0, None);
    limits
        .events_if(&tenant, ip(1), 1, false, Some(&cut), false)
        .unwrap();
    {
        let mut state = limits.0.lock().unwrap();
        for key in [
            Key::Project(tenant.tenant.project_id),
            Key::Organization(tenant.tenant.organization_id),
        ] {
            let bucket = state.buckets.get_mut(&key).unwrap();
            *bucket = bucket.debit(6600);
        }
    }
    tenant.plan.state = EntitlementState::Trial {
        trial_eligible: true,
    };
    assert!(
        limits
            .events_if(&tenant, ip(1), 1, false, Some(&cut), false)
            .is_err()
    );
    tenant.plan.state = EntitlementState::Paid;
    limits
        .events_if(&tenant, ip(1), 1, false, Some(&cut), false)
        .unwrap();
    {
        let state = limits.0.lock().unwrap();
        assert_eq!(
            state.buckets[&Key::Project(tenant.tenant.project_id)].debt,
            1320.0
        );
        assert_eq!(
            state.buckets[&Key::Organization(tenant.tenant.organization_id)].debt,
            1320.0
        );
    }
    let high = snapshot(20, 0, None);
    limits.observe_snapshot(&high);
    let low = snapshot(2, 0, None);
    limits.observe_snapshot(&low);
    let state = limits.0.lock().unwrap();
    assert!((state.buckets[&Key::Project(tenant.tenant.project_id)].debt - 660.0).abs() < 1e-8);
}

#[tokio::test(start_paused = true)]
async fn silent_expiry_clamps_at_the_boundary_before_refilling_unknown_capacity() {
    for mode in 0..3 {
        let limits = RateLimits::default();
        let tenant = tenant();
        let first = snapshot(1, 0, None);
        limits
            .events_if(&tenant, ip(1), 1, false, Some(&first), false)
            .unwrap();
        {
            let mut state = limits.0.lock().unwrap();
            let bucket = state
                .buckets
                .get_mut(&Key::Project(tenant.tenant.project_id))
                .unwrap();
            *bucket = bucket.debit(13200);
        }
        tokio::time::advance(Duration::from_secs(31)).await;
        if mode == 2 {
            limits.invalidate_snapshot(next_revision());
        }
        let next = (mode > 0).then(|| snapshot(1, 0, None));
        limits
            .events_if(&tenant, ip(1), 1, false, next.as_ref(), false)
            .unwrap();
        let state = limits.0.lock().unwrap();
        assert!(
            (state.buckets[&Key::Project(tenant.tenant.project_id)].debt - 6545.0).abs() < 1e-8
        );
    }
}

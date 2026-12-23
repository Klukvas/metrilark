use super::*;
#[test]
fn ipv4_and_mapped_share_24_ipv6_uses_48() {
    let key = [17; 32];
    let digest = |ip: &str| hash(&key, ip.parse().unwrap());
    assert_eq!(digest("192.0.2.1"), digest("192.0.2.255"));
    assert_eq!(digest("192.0.2.1"), digest("::ffff:192.0.2.1"));
    assert_ne!(digest("192.0.2.1"), digest("192.0.3.1"));
    assert_eq!(
        digest("2001:db8:abcd:1::1"),
        digest("2001:db8:abcd:ffff::1")
    );
    assert_ne!(digest("2001:db8:abcd::1"), digest("2001:db8:abce::1"));
}
#[test]
fn hard_capacity_overflow_and_rotation_transfer_delete_old_entry() {
    let now = Instant::now();
    let ip = Some("192.0.2.1".parse().unwrap());
    let mut prefixes = Prefixes::new(1, now);
    let (old, bucket) = prefixes.get(ip, None, now, 0.0).unwrap();
    prefixes.put(old, bucket.debit(200));
    assert!(
        prefixes
            .get(Some("192.0.3.1".parse().unwrap()), None, now, 0.0)
            .is_none()
    );
    // The prefix remained active until rotation.
    prefixes.put_at(
        old,
        Bucket::new(nominal::IP_REQUEST.limit(None), now).debit(200),
        now + ROTATION - Duration::from_secs(1),
    );
    let rotated = prefixes.rotated;
    prefixes.rotate(rotated + ROTATION);
    let (new, bucket) = prefixes.get(ip, None, now + ROTATION, 0.0).unwrap();
    assert!(old != new);
    assert_eq!(bucket.debt, 200.0);
    assert!(!prefixes.cache.contains_key(&old));
    assert!(prefixes.cache.contains_key(&new));
    assert!(prefixes.previous.is_some());
    prefixes.rotate(rotated + ROTATION * 3);
    assert!(
        prefixes.previous.is_none(),
        "a skipped hour cannot retain an ancient key"
    );
}
#[test]
fn request_and_environment_entries_share_one_bound() {
    let now = Instant::now();
    let ip = Some("192.0.2.1".parse().unwrap());
    let mut prefixes = Prefixes::new(2, now);
    assert!(prefixes.get(ip, None, now, 0.0).is_some());
    assert!(
        prefixes
            .get(ip, Some(Uuid::from_u128(1)), now, 0.0)
            .is_some()
    );
    assert!(
        prefixes
            .get(ip, Some(Uuid::from_u128(2)), now, 0.0)
            .is_none()
    );
}
#[test]
fn configured_cache_idle_time_and_total_bound_are_normative() {
    let prefixes = Prefixes::new(PREFIX_CAPACITY, Instant::now());
    assert_eq!(prefixes.cache.policy().max_capacity(), Some(100_000));
    assert_eq!(
        prefixes.cache.policy().time_to_idle(),
        Some(Duration::from_secs(120))
    );
}

#[test]
fn idle_router_rotates_keys_even_after_its_build_runtime_is_dropped() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let limits = {
        let _entered = runtime.enter();
        let limits = std::sync::Arc::new(crate::admission::RateLimits::default());
        limits.0.lock().unwrap().prefixes.rotation = Duration::from_millis(40);
        limits.start_maintenance();
        limits
    };
    drop(runtime);
    let (original, mut rotated) = {
        let state = limits.0.lock().unwrap();
        (state.prefixes.current, state.prefixes.rotated)
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut previous = original;
    let mut changes = 0;
    while changes < 2 {
        {
            let state = limits.0.lock().unwrap();
            if state.prefixes.current != previous {
                if state.prefixes.rotated.duration_since(rotated) == state.prefixes.rotation {
                    assert_eq!(state.prefixes.previous, Some(previous));
                } else {
                    // The observing test thread may miss multiple generations.
                    assert_ne!(state.prefixes.previous, Some(previous));
                }
                assert_ne!(state.prefixes.previous, Some(state.prefixes.current));
                previous = state.prefixes.current;
                rotated = state.prefixes.rotated;
                changes += 1;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "idle rotation stopped"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_ne!(limits.0.lock().unwrap().prefixes.previous, Some(original));
    let stopped = limits.1.shutdown.clone();
    drop(limits);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !*stopped.0.lock().unwrap() {
        assert!(
            std::time::Instant::now() < deadline,
            "rotation owner did not shut down"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}
#[test]
fn scale_publications_never_refresh_prefix_idle_expiry() {
    let now = Instant::now();
    let mut prefixes = Prefixes::new(1, now);
    // Moka uses its real monotonic clock, independently of paused Tokio time.
    prefixes.cache = Cache::builder()
        .max_capacity(1)
        .time_to_idle(Duration::from_millis(200))
        .build();
    let (key, _) = prefixes
        .get(Some("192.0.2.1".parse().unwrap()), None, now, 0.0)
        .unwrap();
    prefixes.cache.run_pending_tasks();
    for scale in [1.1, 0.55, 1.1] {
        std::thread::sleep(Duration::from_millis(80));
        prefixes.resize(scale, Instant::now(), 0.0);
    }
    assert!(!prefixes.cache.contains_key(&key));
    prefixes.cache.run_pending_tasks();
    assert!(
        prefixes
            .get(
                Some("192.0.3.1".parse().unwrap()),
                None,
                Instant::now(),
                0.0
            )
            .is_some()
    );
}

#[test]
fn construction_outside_tokio_still_starts_idle_key_rotation() {
    let limits = std::sync::Arc::new(crate::admission::RateLimits::default());
    let original = {
        let mut state = limits.0.lock().unwrap();
        state.prefixes.rotated = std::time::Instant::now() - ROTATION * 2;
        state.prefixes.previous = Some([19; 32]);
        state.prefixes.current
    };
    limits.start_maintenance();
    let until = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        {
            let state = limits.0.lock().unwrap();
            if state.prefixes.current != original {
                assert!(state.prefixes.previous.is_none());
                break;
            }
        }
        assert!(
            std::time::Instant::now() < until,
            "idle rotation thread did not run"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn shared_slots_reclaim_expiry_in_both_namespaces_and_replacement_keeps_one_slot() {
    let now = Instant::now();
    let mut ordinary = Prefixes::new(2, now);
    let mut failed = Prefixes::failed(2, now, ordinary.slots.clone(), nominal::FAILED_TOKEN.prefix);
    for prefixes in [&mut ordinary, &mut failed] {
        prefixes.cache = Cache::builder()
            .max_capacity(2)
            .time_to_idle(Duration::from_millis(10))
            .eviction_listener(|_, entry: Entry, cause| {
                if cause != moka::notification::RemovalCause::Replaced {
                    entry._slot.removed(entry.generation);
                }
            })
            .build();
    }
    let (key, bucket) = ordinary
        .get(Some("192.0.2.1".parse().unwrap()), None, now, 0.0)
        .unwrap();
    for _ in 0..100 {
        ordinary.put(key, bucket.clone());
    }
    assert_eq!(
        ordinary.slots.used(),
        1,
        "same-key replacement shares its existing slot"
    );
    assert!(
        failed
            .get(Some("203.0.113.1".parse().unwrap()), None, now, 0.0)
            .is_some()
    );
    assert_eq!(ordinary.slots.used(), 2);
    std::thread::sleep(Duration::from_millis(30));
    ordinary.maintain();
    failed.maintain();
    assert_eq!(ordinary.slots.used(), 0);
    assert!(
        ordinary
            .get(
                Some("198.51.100.1".parse().unwrap()),
                None,
                Instant::now(),
                0.0
            )
            .is_some()
    );
}

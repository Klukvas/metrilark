use super::*;
use crate::admission::tests::snapshot;
fn key(index: u128) -> TokenHash {
    TokenHash {
        digest: index.to_le_bytes().repeat(2).try_into().unwrap(),
        project: Uuid::from_u128(1),
        environment: Uuid::from_u128(2),
        source: "trusted_server",
    }
}
#[tokio::test(start_paused = true)]
async fn token_cache_is_bounded_lru_with_absolute_sixty_second_ttl_and_binding() {
    let rates = RateLimits::default();
    for index in 0..10_000 {
        rates.remember_unknown_token(key(index));
    }
    assert!(rates.token_unknown(key(0)));
    rates.remember_unknown_token(key(10_000));
    {
        let state = rates.0.lock().unwrap();
        assert!(state.unknown_tokens.entry_count() <= 10_000);
    }
    assert!(
        rates.token_unknown(key(0)),
        "LRU hit preserves the oldest insertion"
    );
    assert!(
        !rates.token_unknown(key(1)),
        "least recently used entry evicted"
    );
    for changed in [
        TokenHash {
            project: Uuid::nil(),
            ..key(0)
        },
        TokenHash {
            environment: Uuid::nil(),
            ..key(0)
        },
        TokenHash {
            source: "public_browser",
            ..key(0)
        },
    ] {
        assert!(!rates.token_unknown(changed));
    }
    tokio::time::advance(Duration::from_secs(59)).await;
    assert!(rates.token_unknown(key(0)));
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(
        !rates.token_unknown(key(0)),
        "hits never extend negative TTL"
    );
}
#[tokio::test(start_paused = true)]
async fn failed_lookup_scaling_resize_and_overflow_preserve_debt() {
    let rates = Arc::new(RateLimits::new(1));
    let ip = Some("192.0.2.1".parse().unwrap());
    let first = snapshot(1, 0, None);
    for _ in 0..5 {
        rates
            .reserve_diagnostic(ip, Some(&first))
            .expect("failure budget")
            .failed();
    }
    assert!(matches!(
        rates.reserve_diagnostic(ip, Some(&first)),
        Err(FailedLookupRefusal::Prefix(_))
    ));
    let smaller = snapshot(4, 0, None);
    assert!(matches!(
        rates.reserve_diagnostic(ip, Some(&smaller)),
        Err(FailedLookupRefusal::Prefix(_))
    ));
    // New prefixes which cannot fit the LRU share the hour-rate overflow.
    let other = Some("203.0.113.1".parse().unwrap());
    rates
        .reserve_diagnostic(other, Some(&smaller))
        .expect("overflow")
        .failed();
    assert!(matches!(
        rates.reserve_diagnostic(None, Some(&smaller)),
        Err(FailedLookupRefusal::Prefix(_))
    ));
}

#[test]
fn all_one_hundred_thousand_slots_remain_available_to_ordinary_prefixes() {
    let rates = RateLimits::default();
    let now = Instant::now();
    let mut state = rates.0.lock().unwrap();
    for index in 0..100_000u32 {
        let address =
            std::net::Ipv6Addr::new(0x2001, (index >> 16) as u16, index as u16, 0, 0, 0, 0, 1);
        assert!(
            state
                .prefixes
                .get(Some(address.into()), None, now, 0.0)
                .is_some()
        );
    }
    assert_eq!(state.prefixes.slots.used(), 100_000);
    assert_eq!(state.prefixes.cache_size_for_test(), 100_000);
}
#[tokio::test(start_paused = true)]
async fn mixed_prefix_namespaces_share_one_aggregate_bound() {
    let rates = Arc::new(RateLimits::new(12));
    for prefix in 0..6 {
        let ip = Some(format!("192.0.{prefix}.1").parse().unwrap());
        assert!(rates.request(ip, None).is_ok());
    }
    for prefix in 6..12 {
        let ip = Some(format!("192.0.{prefix}.1").parse().unwrap());
        rates.reserve_diagnostic(ip, None).unwrap().failed();
    }
    {
        let state = rates.0.lock().unwrap();
        assert_eq!(state.prefixes.slots.used(), 12);
        assert_eq!(
            state.prefixes.cache_size_for_test() + state.failed.prefixes.cache_size_for_test(),
            12
        );
    }
    for prefix in 12..100 {
        let ip = Some(format!("192.0.{prefix}.1").parse().unwrap());
        let _ = rates.request(ip, None);
        let _ = rates.reserve_diagnostic(ip, None);
        assert!(rates.0.lock().unwrap().prefixes.slots.used() <= 12);
    }
}
#[tokio::test(start_paused = true)]
async fn pending_identity_and_slot_survive_eviction_and_hmac_rotation() {
    let rates = Arc::new(RateLimits::new(1));
    let ip = Some("192.0.2.1".parse().unwrap());
    let first = rates.reserve_diagnostic(ip, None).unwrap();
    {
        let mut state = rates.0.lock().unwrap();
        state
            .failed
            .prefixes
            .rotate(std::time::Instant::now() + Duration::from_secs(3600));
        state.failed.prefixes.evict_for_test();
        assert_eq!(
            state.prefixes.slots.used(),
            1,
            "active identity keeps its shared slot"
        );
    }
    let second = rates.reserve_diagnostic(ip, None).unwrap();
    assert!(matches!(
        rates.reserve_diagnostic(ip, None),
        Err(FailedLookupRefusal::Prefix(_))
    ));
    first.released();
    second.failed();
    rates.reserve_diagnostic(ip, None).unwrap().failed();
    assert!(matches!(
        rates.reserve_diagnostic(ip, None),
        Err(FailedLookupRefusal::Prefix(_))
    ));
    let state = rates.0.lock().unwrap();
    assert_eq!(state.prefixes.slots.used(), 1);
    assert!(state.failed.pending.is_empty());
    assert_eq!(state.failed.service_pending, 0);
}

#[tokio::test(start_paused = true)]
async fn refused_new_diagnostic_prefixes_do_not_occupy_ordinary_capacity() {
    let rates = Arc::new(RateLimits::new(100));
    for prefix in 0..55 {
        rates
            .reserve_diagnostic(Some(format!("192.0.{prefix}.1").parse().unwrap()), None)
            .unwrap()
            .failed();
    }
    for prefix in 55..255 {
        assert!(matches!(
            rates.reserve_diagnostic(Some(format!("192.0.{prefix}.1").parse().unwrap()), None),
            Err(FailedLookupRefusal::Service)
        ));
        assert_eq!(rates.0.lock().unwrap().prefixes.slots.used(), 55);
    }
    for prefix in 0..45 {
        assert!(
            rates
                .request(Some(format!("198.51.{prefix}.1").parse().unwrap()), None)
                .is_ok()
        );
    }
    let state = rates.0.lock().unwrap();
    assert_eq!(state.prefixes.cache_size_for_test(), 45);
    assert_eq!(state.failed.prefixes.cache_size_for_test(), 55);
    assert_eq!(state.prefixes.slots.used(), 100);
}

#[tokio::test(start_paused = true)]
async fn reclaimed_slot_does_not_bypass_overflow_debt_or_pending_searches() {
    for complete_failure in [false, true] {
        let rates = Arc::new(RateLimits::new(1));
        let occupied = Some("192.0.2.1".parse().unwrap());
        rates.request(occupied, None).unwrap();
        let overflow = Some("203.0.113.1".parse().unwrap());
        let first = rates.reserve_diagnostic(overflow, None).unwrap();
        let second = rates.reserve_diagnostic(overflow, None).unwrap();
        let pending = if complete_failure {
            first.failed();
            second.failed();
            None
        } else {
            Some((first, second))
        };
        {
            let state = rates.0.lock().unwrap();
            state.prefixes.evict_for_test();
            assert_eq!(state.prefixes.slots.used(), 0);
        }
        // A hit on the previous generation migrates even on refusal; the
        // same member remains recognizable at the next rotation as well.
        for elapsed in [3600, 7200] {
            rates
                .0
                .lock()
                .unwrap()
                .failed
                .prefixes
                .rotate(std::time::Instant::now() + Duration::from_secs(elapsed));
            assert!(
                matches!(
                    rates.reserve_diagnostic(overflow, None),
                    Err(FailedLookupRefusal::Prefix(_))
                ),
                "a freed LRU slot or HMAC rotation must not reset overflow"
            );
        }
        let newcomer = Some("198.51.100.1".parse().unwrap());
        rates
            .reserve_diagnostic(newcomer, None)
            .expect("a new prefix can occupy the freed slot")
            .failed();
        rates
            .reserve_diagnostic(newcomer, None)
            .expect("a new prefix retains its own burst")
            .failed();
        assert!(matches!(
            rates.reserve_diagnostic(newcomer, None),
            Err(FailedLookupRefusal::Prefix(_))
        ));
        assert!(
            matches!(
                rates.reserve_diagnostic(overflow, None),
                Err(FailedLookupRefusal::Prefix(_))
            ),
            "new prefix activity cannot forgive the original overflow member"
        );
        assert_eq!(rates.0.lock().unwrap().prefixes.slots.used(), 1);
        drop(pending);
    }
}

#[tokio::test(start_paused = true)]
async fn missing_peer_overflow_does_not_spend_a_new_identifiable_prefix_budget() {
    for complete_failure in [false, true] {
        let rates = Arc::new(RateLimits::new(2));
        let first = rates.reserve_diagnostic(None, None).unwrap();
        let second = rates.reserve_diagnostic(None, None).unwrap();
        let pending = if complete_failure {
            first.failed();
            second.failed();
            None
        } else {
            Some((first, second))
        };
        assert!(matches!(
            rates.reserve_diagnostic(None, None),
            Err(FailedLookupRefusal::Prefix(_))
        ));
        let ip = Some("192.0.2.1".parse().unwrap());
        rates
            .reserve_diagnostic(ip, None)
            .expect("new IP has its own burst")
            .failed();
        rates
            .reserve_diagnostic(ip, None)
            .expect("new IP retains its second token")
            .failed();
        assert!(matches!(
            rates.reserve_diagnostic(ip, None),
            Err(FailedLookupRefusal::Prefix(_))
        ));
        drop(pending);
    }
}

#[tokio::test(start_paused = true)]
async fn refused_identifiable_lookup_does_not_quarantine_missing_peer_debt() {
    for complete_failure in [false, true] {
        let rates = Arc::new(RateLimits::new(1));
        rates
            .request(Some("192.0.2.1".parse().unwrap()), None)
            .unwrap();
        let first = rates.reserve_diagnostic(None, None).unwrap();
        let second = rates.reserve_diagnostic(None, None).unwrap();
        let pending = if complete_failure {
            first.failed();
            second.failed();
            None
        } else {
            Some((first, second))
        };
        let ip = Some("203.0.113.1".parse().unwrap());
        assert!(matches!(
            rates.reserve_diagnostic(ip, None),
            Err(FailedLookupRefusal::Prefix(_))
        ));
        rates.0.lock().unwrap().prefixes.evict_for_test();
        rates
            .reserve_diagnostic(ip, None)
            .expect("refused searches never joined overflow")
            .failed();
        rates
            .reserve_diagnostic(ip, None)
            .expect("missing-peer debt stays separate")
            .failed();
        drop(pending);
    }
}

#[tokio::test(start_paused = true)]
async fn overflow_metadata_tracks_only_outstanding_debits_and_pending() {
    let rates = Arc::new(RateLimits::new(1));
    rates
        .request(Some("192.0.2.1".parse().unwrap()), None)
        .unwrap();
    for index in 0..1000 {
        let ip = Some(
            format!("198.{}.{}.1", index / 256, index % 256)
                .parse()
                .unwrap(),
        );
        // Successful completions never retain membership or consume failures.
        rates.reserve_diagnostic(ip, None).unwrap().released();
        let state = rates.0.lock().unwrap();
        assert_eq!(state.failed.overflow.members(), 0);
        assert_eq!(state.failed.overflow.debits(), 0);
    }
    // Thousands of different accepted failures over many refill intervals
    // cannot accumulate expired HMAC identities or debt records.
    for index in 0..1000 {
        rates
            .request(Some("192.0.2.1".parse().unwrap()), None)
            .unwrap();
        let ip = Some(
            format!("203.{}.{}.1", index / 256, index % 256)
                .parse()
                .unwrap(),
        );
        if let Ok(permit) = rates.reserve_diagnostic(ip, None) {
            permit.failed();
        }
        {
            let state = rates.0.lock().unwrap();
            assert!(state.failed.overflow.members() <= 12);
            assert!(state.failed.overflow.debits() <= 12);
            assert!(state.prefixes.slots.used() <= 1);
        }
        tokio::time::advance(Duration::from_secs(180)).await;
    }
    tokio::time::advance(Duration::from_secs(3600)).await;
    rates.reserve_diagnostic(None, None).unwrap().released();
    let state = rates.0.lock().unwrap();
    assert_eq!(state.failed.overflow.members(), 0);
    assert_eq!(state.failed.overflow.debits(), 0);
}

#[tokio::test(start_paused = true)]
async fn overflow_refill_releases_only_repaid_members_and_is_not_replayed() {
    let rates = Arc::new(RateLimits::new(1));
    rates
        .request(Some("192.0.2.1".parse().unwrap()), None)
        .unwrap();
    let first = Some("203.0.113.1".parse().unwrap());
    let second = Some("198.51.100.1".parse().unwrap());
    rates.reserve_diagnostic(first, None).unwrap().failed();
    rates.reserve_diagnostic(second, None).unwrap().failed();
    rates.0.lock().unwrap().prefixes.evict_for_test();
    tokio::time::advance(Duration::from_secs(180)).await;
    for _ in 0..10 {
        let permit = rates
            .reserve_diagnostic(Some("192.0.3.1".parse().unwrap()), None)
            .unwrap();
        assert!(permit.identity.is_some(), "new prefix owns the free slot");
        permit.released();
        let state = rates.0.lock().unwrap();
        assert_eq!(state.failed.overflow.members(), 2);
        assert_eq!(state.failed.overflow.debits(), 2);
        assert!((state.failed.prefixes.overflow.debt - 1.45).abs() < 1e-9);
    }
    tokio::time::advance(Duration::from_secs(180)).await;
    let paid = rates.reserve_diagnostic(first, None).unwrap();
    assert!(
        paid.identity.is_some(),
        "fully repaid member may own a slot"
    );
    paid.released();
    let outstanding = rates.reserve_diagnostic(second, None).unwrap();
    assert!(
        outstanding.identity.is_none(),
        "unpaid member stays in overflow"
    );
    outstanding.released();
    assert_eq!(rates.0.lock().unwrap().failed.overflow.members(), 1);
}

#[tokio::test(start_paused = true)]
async fn unreleased_permit_spends_failure_budget_and_released_one_does_not() {
    let rates = Arc::new(RateLimits::new(1));
    let ip = Some("192.0.2.1".parse().unwrap());
    for _ in 0..5 {
        rates.reserve_diagnostic(ip, None).unwrap().released();
    }
    // A cancelled request drops its permit without an outcome.
    drop(rates.reserve_diagnostic(ip, None).unwrap());
    rates.reserve_diagnostic(ip, None).unwrap().failed();
    assert!(matches!(
        rates.reserve_diagnostic(ip, None),
        Err(FailedLookupRefusal::Prefix(_))
    ));
}

#[tokio::test(start_paused = true)]
async fn backend_key_limiter_is_bounded_and_separate_from_the_other_kinds() {
    let rates = Arc::new(RateLimits::new(20));
    // Many distinct prefixes: the shared slots cap what the limiter keeps.
    for prefix in 0..200 {
        let ip = Some(format!("192.0.{prefix}.1").parse().unwrap());
        if let Ok(permit) = rates.reserve_failed(LookupKind::BackendKey, ip, None) {
            permit.failed();
        }
        let state = rates.0.lock().unwrap();
        assert!(state.prefixes.slots.used() <= 20);
        assert!(state.failed_backend_key.prefixes.cache_size_for_test() <= 20);
    }
    let ip = Some("203.0.113.1".parse().unwrap());
    let rates = Arc::new(RateLimits::new(100));
    for _ in 0..11 {
        rates
            .reserve_failed(LookupKind::BackendKey, ip, None)
            .unwrap()
            .failed();
    }
    assert!(matches!(
        rates.reserve_failed(LookupKind::BackendKey, ip, None),
        Err(FailedLookupRefusal::Prefix(_))
    ));
    // An enumeration of backend keys never spends the other budgets.
    rates.reserve_diagnostic(ip, None).unwrap().failed();
    rates
        .reserve_failed(LookupKind::PublicId, ip, None)
        .unwrap()
        .failed();
}

#[tokio::test(start_paused = true)]
async fn hmac_rotation_carries_and_then_ages_the_backend_key_buckets() {
    let rates = Arc::new(RateLimits::new(100));
    let ip = Some("192.0.2.1".parse().unwrap());
    for _ in 0..11 {
        rates
            .reserve_failed(LookupKind::BackendKey, ip, None)
            .unwrap()
            .failed();
    }
    let hour = Duration::from_secs(3600);
    let start = std::time::Instant::now();
    rates
        .0
        .lock()
        .unwrap()
        .failed_backend_key
        .rotate(start + hour);
    assert!(
        matches!(
            rates.reserve_failed(LookupKind::BackendKey, ip, None),
            Err(FailedLookupRefusal::Prefix(_))
        ),
        "the bucket moves to the new key with the previous one"
    );
    let mut state = rates.0.lock().unwrap();
    state.failed_backend_key.rotate(start + hour * 2);
    state.failed_backend_key.rotate(start + hour * 3);
    drop(state);
    assert!(
        rates
            .reserve_failed(LookupKind::BackendKey, ip, None)
            .is_ok(),
        "two generations later nothing is carried"
    );
}

#[tokio::test(start_paused = true)]
async fn peeking_zero_a_changes_nothing() {
    let rates = Arc::new(RateLimits::new(100));
    let ip = Some("192.0.2.1".parse().unwrap());
    for _ in 0..1000 {
        assert!(rates.request_would_pass(ip, None).is_ok());
    }
    assert_eq!(rates.0.lock().unwrap().prefixes.cache_size_for_test(), 0);
    for _ in 0..275 {
        rates.request(ip, None).unwrap();
    }
    assert!(rates.request_would_pass(ip, None).is_err());
    assert!(rates.request(ip, None).is_err());
    assert!(rates.request_would_pass(None, None).is_ok());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(rates.request_would_pass(ip, None).is_ok());
}

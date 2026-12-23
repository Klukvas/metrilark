//! A key the adapter knew lately, whose record ran out and could not be read
//! again, answers `Expired` for every request, not only the first: the answer
//! rests on a mark of the key, not on the record moka may already have
//! dropped. Each case runs twice, the second time with every record evicted
//! (`evict_records`), so nothing depends on moka's own clock.
use super::super::cache::{RecordCache, cache_key};
use super::super::engine::ControlCore;
use super::fakes::{Core, LIMITS, Reply, Rig, start, template};
use super::{advance, backend, is_expired, is_unavailable, public, secs, served};
use crate::SourceClass;
use crate::http::tests::recorder::CounterLog;
use crate::http::tests::support::{Writer, call, event, request, ring};
use crate::http::{ControlPlane, Credential, Lookup, ingest_router};
use chrono::Duration as Signed;
use std::sync::Arc;
use std::time::Duration;

/// A record loaded, the primary failing, then `age` later.
async fn expired_rig(credential: &Credential, age: Duration, evict: bool) -> Rig {
    let rig = Rig::new();
    rig.loader
        .shape(|record| record.not_after = Some(start() + Signed::seconds(1_000)));
    served(&rig, credential).await;
    rig.loader.set(Reply::Fail);
    advance(age).await;
    if evict {
        rig.core.evict_records();
    }
    rig
}

async fn every_request_expired(rig: &Rig, credential: &Credential) {
    for request in 1..=10 {
        assert!(is_expired(rig, credential).await, "request {request}");
        advance(secs(1)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_backend_key_past_60_seconds_is_expired_for_every_request() {
    for evict in [false, true] {
        let rig = expired_rig(&backend(1), secs(61), evict).await;
        every_request_expired(&rig, &backend(1)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_public_key_past_360_seconds_is_expired_for_every_request() {
    for evict in [false, true] {
        let rig = expired_rig(&public(1), secs(361), evict).await;
        every_request_expired(&rig, &public(1)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_public_key_past_its_not_after_is_expired_for_every_request() {
    for evict in [false, true] {
        let rig = Rig::new();
        rig.loader
            .shape(|record| record.not_after = Some(start() + Signed::seconds(30)));
        served(&rig, &public(1)).await;
        rig.loader.set(Reply::Fail);
        advance(secs(30)).await;
        if evict {
            rig.core.evict_records();
        }
        every_request_expired(&rig, &public(1)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_cold_key_is_unavailable_and_unknown_clears_the_mark() {
    let rig = Rig::new();
    rig.loader.set(Reply::Fail);
    assert!(is_unavailable(&rig, &backend(1)).await, "never known");
    rig.loader.set(Reply::Record);
    served(&rig, &backend(2)).await;
    rig.loader.set(Reply::Unknown);
    assert!(matches!(
        rig.core.refresh(&backend(2)).await,
        Lookup::Unknown
    ));
    advance(secs(61)).await;
    rig.loader.set(Reply::Fail);
    assert!(
        is_unavailable(&rig, &backend(2)).await,
        "revoked: no longer known"
    );
}

/// The record is kept while the UTC clock is behind its send: a failed read
/// answers `Expired`, and once the clock catches up the record serves again.
#[tokio::test(start_paused = true)]
async fn a_utc_clock_stepped_back_reads_again_and_keeps_the_record() {
    let rig = Rig::new();
    let key = public(1);
    served(&rig, &key).await;
    advance(secs(5)).await;
    rig.clock.step(-Signed::seconds(10));
    rig.loader.set(Reply::Fail);
    assert!(is_expired(&rig, &key).await);
    assert_eq!(rig.loader.calls(), 2, "read again");
    rig.clock.step(Signed::seconds(10));
    let record = served(&rig, &key).await;
    assert!(record.fresh(rig.now()));
    assert_eq!(rig.loader.calls(), 2, "the kept record serves");
}

/// A router over a core sharing the rig's loader, budget and clock.
struct Through {
    router: axum::Router,
    core: Arc<Core>,
    writer: Arc<Writer>,
}

impl Through {
    fn new(rig: &Rig) -> Self {
        let core = Arc::new(ControlCore::new(
            rig.loader.clone(),
            rig.budget.clone(),
            rig.clock.clone(),
            LIMITS,
        ));
        let writer = Arc::new(Writer::new());
        let router = ingest_router(writer.clone(), core.clone(), ring()).expect("router");
        Self {
            router,
            core,
            writer,
        }
    }

    async fn send(&self, source: SourceClass) -> u16 {
        call(&self.router, request(source, event().to_string()))
            .await
            .0
    }
}

fn refused(log: &CounterLog, reason: &str) -> u64 {
    log.total(
        "ingest_responses_total",
        &[("status", "503"), ("reason", reason)],
    )
}

/// Before `Expired` only the first request after the end of the window got
/// the expiry cause; the rest, and every one after moka dropped the record,
/// were `cache_miss_error`.
#[tokio::test(start_paused = true)]
async fn every_request_on_an_expired_key_gets_its_cause_and_nothing_is_written() {
    for evict in [false, true] {
        let log = CounterLog::default();
        let _local = metrics::set_default_local_recorder(&log);
        let rig = Rig::new();
        let through = Through::new(&rig);
        through.send(SourceClass::TrustedServer).await;
        through.send(SourceClass::PublicBrowser).await;
        let written = through.writer.calls();
        rig.loader.set(Reply::Fail);
        advance(secs(61)).await;
        if evict {
            through.core.evict_records();
        }
        for _ in 0..3 {
            assert_eq!(through.send(SourceClass::TrustedServer).await, 503);
        }
        assert_eq!(refused(&log, "backend_key_ttl_expired"), 3, "{evict}");
        advance(secs(300)).await;
        if evict {
            through.core.evict_records();
        }
        for _ in 0..3 {
            assert_eq!(through.send(SourceClass::PublicBrowser).await, 503);
        }
        assert_eq!(refused(&log, "stale_if_error_public_id"), 3, "{evict}");
        assert_eq!(refused(&log, "cache_miss_error"), 0, "{evict}");
        assert_eq!(
            through.writer.calls(),
            written,
            "nothing expired is written"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_cold_key_through_the_router_is_a_cache_miss() {
    let log = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    let rig = Rig::new();
    rig.loader.set(Reply::Fail);
    let through = Through::new(&rig);
    assert_eq!(through.send(SourceClass::TrustedServer).await, 503);
    assert_eq!(refused(&log, "cache_miss_error"), 1);
    assert_eq!(through.writer.calls(), 0);
}

/// The mark is the only thing left after an hour: 59 minutes on, a failed
/// read is still an expiry; 61 minutes on, a cold miss.
#[tokio::test(start_paused = true)]
async fn the_known_mark_lasts_one_hour() {
    for (age, expired) in [(secs(59 * 60), true), (secs(61 * 60), false)] {
        let rig = Rig::new();
        served(&rig, &public(1)).await;
        rig.loader.set(Reply::Fail);
        advance(age).await;
        let answer = rig.core.lookup(&public(1)).await;
        assert_eq!(
            matches!(answer, Lookup::Expired),
            expired,
            "{age:?}: {answer:?}"
        );
        assert_eq!(matches!(answer, Lookup::Unavailable), !expired);
    }
}

#[tokio::test(start_paused = true)]
async fn unknown_clears_the_mark_after_the_record_is_gone() {
    let rig = Rig::new();
    served(&rig, &backend(1)).await;
    advance(secs(1)).await;
    rig.core.evict_records();
    rig.loader.set(Reply::Unknown);
    assert!(matches!(
        rig.core.refresh(&backend(1)).await,
        Lookup::Unknown
    ));
    advance(secs(61)).await;
    rig.loader.set(Reply::Fail);
    assert!(
        is_unavailable(&rig, &backend(1)).await,
        "revoked: not known"
    );
}

/// A request that saw the old record expire must not drop the newer one a
/// concurrent load has just stored: only the record it saw goes.
#[tokio::test(start_paused = true)]
async fn forgetting_an_expired_record_spares_a_newer_one() {
    let cache = RecordCache::new();
    let key = cache_key(&public(1));
    let old = template();
    let sent_old = old.fetched_at;
    advance(secs(1)).await;
    let newer = crate::http::Resolved {
        fetched_at: tokio::time::Instant::now(),
        ..template()
    };
    let sent_new = newer.fetched_at;
    cache.loaded(key, old);
    cache.loaded(key, newer);
    cache.forget(&key, sent_old);
    assert_eq!(cache.positive(&key).map(|r| r.fetched_at), Some(sent_new));
    cache.forget(&key, sent_new);
    assert!(cache.positive(&key).is_none());
}

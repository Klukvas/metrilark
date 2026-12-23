//! The newest successful load, which ingest's readiness follows (ADR-0001
//! §13, addendum of 2026-12-21): every path that reads a record that could
//! be served stale counts; a failure, an "unknown", a backend key or a record
//! past its hard deadline does not, and the horizon ends exactly where the
//! stale public record stops being served.
use super::fakes::{Reply, Rig, start};
use super::{advance, backend, is_expired, is_unknown, millis, public, secs, served};
use crate::http::{ControlPlane, Lookup};
use chrono::Duration as Signed;
use std::time::Duration;

#[tokio::test(start_paused = true)]
async fn a_cold_core_and_failed_or_unknown_reads_hold_nothing() {
    let rig = Rig::new();
    let last = rig.core.last_load();
    assert_eq!(last.age(), None);
    rig.loader.set(Reply::Fail);
    assert!(matches!(
        rig.core.lookup(&public(1)).await,
        Lookup::Unavailable
    ));
    rig.loader.set(Reply::Unknown);
    assert!(is_unknown(&rig, &public(2)).await);
    assert_eq!(last.age(), None);
    assert!(!last.within_stale_horizon());
}

#[tokio::test(start_paused = true)]
async fn a_request_load_and_a_refresh_count() {
    let rig = Rig::new();
    let last = rig.core.last_load();
    served(&rig, &public(1)).await;
    assert_eq!(last.age(), Some(Duration::ZERO));
    advance(secs(10)).await;
    assert!(matches!(
        rig.core.refresh(&public(1)).await,
        Lookup::Resolved(_)
    ));
    assert_eq!(last.age(), Some(Duration::ZERO), "the refresh counts");
}

/// A backend key is never served stale, so its loads hold nothing a failed
/// read could serve: neither a lookup nor a refresh stamps.
#[tokio::test(start_paused = true)]
async fn backend_loads_do_not_count() {
    let rig = Rig::new();
    let last = rig.core.last_load();
    served(&rig, &backend(1)).await;
    assert!(matches!(
        rig.core.refresh(&backend(2)).await,
        Lookup::Resolved(_)
    ));
    assert_eq!(rig.loader.calls(), 2);
    assert_eq!(last.age(), None);
    served(&rig, &public(1)).await;
    assert_eq!(last.age(), Some(Duration::ZERO), "a public load stamps");
}

/// A public record already past its hard deadline cannot be served at all.
#[tokio::test(start_paused = true)]
async fn a_record_past_its_hard_deadline_does_not_count() {
    let rig = Rig::new();
    let last = rig.core.last_load();
    rig.loader
        .shape(|record| record.not_after = Some(start() - Signed::seconds(1)));
    let _ = rig.core.lookup(&public(1)).await;
    assert_eq!(rig.loader.calls(), 1);
    assert_eq!(last.age(), None);
}

/// The stamp is the send of the read, as the stale window counts it, not the
/// moment the answer arrived.
#[tokio::test(start_paused = true)]
async fn the_stamp_is_the_send_instant_of_a_slow_read() {
    let rig = Rig::new();
    let last = rig.core.last_load();
    rig.loader.set(Reply::Slow(millis(250)));
    served(&rig, &public(1)).await;
    assert_eq!(last.age(), Some(millis(250)));
}

#[tokio::test(start_paused = true)]
async fn a_background_refresh_counts_and_cache_hits_do_not() {
    let rig = Rig::new();
    let last = rig.core.last_load();
    let key = public(1);
    served(&rig, &key).await;
    advance(secs(30)).await;
    served(&rig, &key).await;
    assert_eq!(last.age(), Some(secs(30)), "a fresh hit reads nothing");
    advance(secs(15)).await;
    served(&rig, &key).await;
    advance(Duration::ZERO).await;
    assert_eq!(
        rig.loader.calls(),
        2,
        "the hit at 45 s refreshed in the background"
    );
    assert_eq!(last.age(), Some(Duration::ZERO));
}

/// The control plane goes away after a load: the horizon lasts exactly as
/// long as the stale public record is served, and a load after the outage
/// starts it again.
#[tokio::test(start_paused = true)]
async fn the_horizon_matches_the_stale_window_and_a_recovery_restarts_it() {
    let rig = Rig::new();
    let last = rig.core.last_load();
    let key = public(1);
    served(&rig, &key).await;
    rig.loader.set(Reply::Fail);
    advance(secs(359)).await;
    assert!(served(&rig, &key).await.stale_until.is_some());
    assert!(last.within_stale_horizon());
    advance(secs(1)).await;
    assert!(is_expired(&rig, &key).await, "360 s from the send");
    assert!(!last.within_stale_horizon());
    rig.loader.set(Reply::Record);
    advance(secs(10)).await;
    assert_eq!(served(&rig, &key).await.stale_until, None);
    assert!(last.within_stale_horizon(), "the control plane is back");
}

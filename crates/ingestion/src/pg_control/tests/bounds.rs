//! Hard bounds of a record: `not_after` (next plan version, rotated identifier,
//! backend key expiry) and the earliest salt window; stale serving included.
use super::fakes::{Reply, Rig, start};
use super::{advance, backend, is_expired, public, secs, served};
use crate::journal::{Coverage, VisitorSalt};
use chrono::{Duration as Signed, NaiveDate};
use secrecy::SecretSlice;

#[tokio::test(start_paused = true)]
async fn a_fresh_record_ends_at_the_next_plan_version() {
    let rig = Rig::new();
    let bound = start() + Signed::seconds(30);
    rig.loader.shape(|record| record.not_after = Some(bound));
    let key = public(1);
    let record = served(&rig, &key).await;
    assert_eq!(record.not_after, Some(bound));
    rig.loader.set(Reply::Fail);
    advance(secs(29)).await;
    assert_eq!(served(&rig, &key).await.stale_until, None);
    advance(secs(1)).await;
    assert!(is_expired(&rig, &key).await, "not even stale");
    assert_eq!(rig.loader.calls(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_stale_record_ends_at_its_bound() {
    let rig = Rig::new();
    let bound = start() + Signed::seconds(100);
    rig.loader.shape(|record| record.not_after = Some(bound));
    let key = public(1);
    served(&rig, &key).await;
    rig.loader.set(Reply::Fail);
    advance(secs(60)).await;
    let stale = served(&rig, &key).await;
    assert_eq!(stale.stale_until, Some(bound));
    assert_eq!(stale.context.coverage.until, bound);
    advance(secs(39)).await;
    assert!(served(&rig, &key).await.stale_until.is_some());
    advance(secs(1)).await;
    assert!(is_expired(&rig, &key).await);
}

#[tokio::test(start_paused = true)]
async fn a_backend_record_ends_when_its_key_expires() {
    let rig = Rig::new();
    rig.loader
        .shape(|record| record.not_after = Some(start() + Signed::seconds(20)));
    let key = backend(1);
    served(&rig, &key).await;
    rig.loader.set(Reply::Fail);
    advance(secs(19)).await;
    served(&rig, &key).await;
    advance(secs(1)).await;
    assert!(is_expired(&rig, &key).await);
}

#[tokio::test(start_paused = true)]
async fn a_record_leaves_the_cache_with_its_earliest_salt() {
    let rig = Rig::new();
    let salt = |until: i64| VisitorSalt {
        timezone: chrono_tz::UTC,
        analytic_date: NaiveDate::from_ymd_opt(2026, 11, 11).expect("date"),
        usage: Coverage {
            from: start() - Signed::hours(1),
            until: start() + Signed::seconds(until),
        },
        bytes: SecretSlice::from(vec![1; 32]),
    };
    rig.loader.shape(|record| {
        let context = crate::journal::IngestContext {
            salts: vec![salt(500), salt(20)],
            ..record.context.as_ref().clone()
        };
        record.context = std::sync::Arc::new(context);
    });
    let key = public(1);
    served(&rig, &key).await;
    advance(secs(19)).await;
    served(&rig, &key).await;
    assert_eq!(rig.loader.calls(), 1);
    rig.loader.set(Reply::Fail);
    advance(secs(1)).await;
    assert!(is_expired(&rig, &key).await, "salt bytes never outlive it");
    assert_eq!(rig.loader.calls(), 2);
}

//! `not_after`: the hard bounds a record knows from its own rows, each inside
//! the 60 s TTL so that only the bound can end the record, checked on the
//! core's own clock on both sides of the bound.
use super::{Live, ManualClock, admin_exec, backend, primary, public};
use crate::http::Resolved;
use chrono::{DateTime, Duration, Utc};

async fn instant(live: &Live, sql: &str) -> DateTime<Utc> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(live.admin())
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
}

/// The record ends exactly at `bound`: valid a millisecond before, not at it.
fn ends_at(record: &Resolved, clock: &ManualClock, bound: DateTime<Utc>) {
    assert!(
        bound < record.fetched_at_utc + Duration::seconds(60),
        "the bound must fall inside the TTL to be the one that ends the record"
    );
    assert_eq!(record.not_after, Some(bound));
    assert_eq!(record.context.coverage.until, bound);
    clock.set(bound - Duration::milliseconds(1));
    assert!(record.fresh(clock.now()), "valid just before the bound");
    clock.set(bound);
    assert!(!record.fresh(clock.now()), "nothing outlives the bound");
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn a_rotated_identifier_ends_at_its_valid_until() {
    let live = Live::new("Europe/Berlin").await;
    let rotate = format!(
        "UPDATE public.public_identifier SET rotated_at = now(), valid_until = now() + interval '30 seconds' WHERE id = '{}' RETURNING valid_until",
        live.seed.public_id
    );
    let valid_until = instant(&live, &rotate).await;
    let clock = ManualClock::real();
    let record = primary(&live.core(&clock), &public()).await;
    ends_at(&record, &clock, valid_until);
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn a_backend_key_ends_at_its_expiry() {
    let live = Live::new("Europe/Berlin").await;
    let expire = format!(
        "UPDATE public.backend_key SET expires_at = now() + interval '30 seconds' WHERE id = '{}' RETURNING expires_at",
        live.seed.backend_id
    );
    let expires_at = instant(&live, &expire).await;
    let clock = ManualClock::real();
    let key = primary(&live.core(&clock), &backend()).await;
    ends_at(&key, &clock, expires_at);
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn every_record_ends_at_the_next_plan_version() {
    let live = Live::new("Europe/Berlin").await;
    let version = format!(
        "INSERT INTO public.plan_version (organization_id, version, effective_from, limits_effective_at, plan_id, included_events, stop_point_pct, tolerance, staging_limit) VALUES ('{}', 2, date_trunc('hour', now(), 'UTC') + interval '1 hour', date_trunc('hour', now(), 'UTC') + interval '1 hour', 'trial', 100000, 100, 4000, 10000) RETURNING effective_from",
        live.seed.organization
    );
    let next_version = instant(&live, &version).await;
    let later = format!(
        "UPDATE public.backend_key SET expires_at = now() + interval '1 day' WHERE id = '{}'",
        live.seed.backend_id
    );
    admin_exec(live.admin(), &later).await;
    // The core's clock half a minute before the version: the load sees
    // version 1 in effect and version 2 inside the TTL.
    for credential in [backend(), public()] {
        let clock = ManualClock::at(next_version - Duration::seconds(30));
        let record = primary(&live.core(&clock), &credential).await;
        assert_eq!(record.context.cp_version, 1, "version 1 is still in effect");
        let mut versions: Vec<_> = record
            .context
            .tariff_versions
            .iter()
            .map(|version| (version.effective_from, version.version))
            .collect();
        versions.sort();
        assert_eq!(
            versions,
            vec![(live.seed.trial_started_at, 1), (next_version, 2)]
        );
        ends_at(&record, &clock, next_version);
    }
}

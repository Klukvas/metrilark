//! What one load reads: identities, plan, salts and the definite answers.
use super::super::super::source::{LoadError, RecordLoader};
use super::{
    Live, ManualClock, admin_exec, backend, credential, primary, public, salt, salt_bytes,
};
use crate::SourceClass;
use crate::fingerprint::{Key, Keyring};
use crate::http::fake::FakeControlPlane;
use crate::http::{
    ControlPlane, EntitlementState, HttpConfig, KeyChannel, Lookup, ProjectState, Resolved,
    ingest_router_with_config,
};
use crate::journal::{EnvKind, JournalWriter, WriteError, WriteInput, WriteOutput};
use crate::retry::FixedJitter;
use axum::body::Body;
use axum::http::Request;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::time::Instant;
use tower::ServiceExt;

async fn salt_rows(live: &Live, zone: &str) -> Vec<(NaiveDate, Vec<u8>)> {
    sqlx::query_as(
        "SELECT local_date, salt FROM public.visitor_salt WHERE timezone = $1 ORDER BY local_date",
    )
    .bind(zone)
    .fetch_all(live.admin())
    .await
    .expect("salt rows")
}

fn same_tenant(live: &Live, record: &Resolved, key_id: uuid::Uuid, source: SourceClass) {
    assert_eq!(record.tenant.organization_id, live.seed.organization);
    assert_eq!(record.tenant.project_id, live.seed.project);
    assert_eq!(record.tenant.environment_id, live.seed.production);
    assert_eq!(record.tenant.env_kind, EnvKind::Production);
    assert_eq!(record.tenant.source_class, source);
    assert_eq!(record.key_id, key_id);
    assert_eq!(record.project_state, ProjectState::Active);
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn both_channels_resolve_under_the_real_login_with_trial_and_todays_salt() {
    let live = Live::new("Europe/Berlin").await;
    assert!(salt_rows(&live, "Europe/Berlin").await.is_empty());
    let clock = ManualClock::real();
    let core = live.core(&clock);
    let record = primary(&core, &public()).await;
    same_tenant(
        &live,
        &record,
        live.seed.public_id,
        SourceClass::PublicBrowser,
    );
    let key = primary(&core, &backend()).await;
    same_tenant(
        &live,
        &key,
        live.seed.backend_id,
        SourceClass::TrustedServer,
    );
    let started = live.seed.trial_started_at;
    for plan in [&record.plan, &key.plan] {
        assert!(matches!(
            plan.state,
            EntitlementState::Trial {
                trial_eligible: true
            }
        ));
        assert_eq!(plan.ingest_allowed_from, Some(started));
        assert_eq!(plan.ingest_stops_at, Some(started + Duration::days(30)));
        assert!(plan.valid(clock.now()) && plan.allows(clock.now()));
    }
    let today = clock
        .now()
        .with_timezone(&chrono_tz::Europe::Berlin)
        .date_naive();
    let created = salt(&record, chrono_tz::Europe::Berlin, today).expect("today's salt");
    let stored = salt_rows(&live, "Europe/Berlin").await;
    let row = stored
        .iter()
        .find(|row| row.0 == today)
        .expect("inserted row");
    assert_eq!(
        salt_bytes(created),
        row.1,
        "the record carries the stored bytes"
    );
    assert_eq!(row.1.len(), 32);
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn unknown_keys_foreign_prefixes_suspension_and_pause() {
    let live = Live::new("Europe/Berlin").await;
    let loader = live.loader();
    let now = Utc::now();
    let unknown = credential(KeyChannel::Backend, "mlk_prod_sk_not-a-key");
    let answer = loader
        .load(
            &unknown,
            Instant::now(),
            now,
            &crate::pg_control::source::LoadProgress::default(),
        )
        .await;
    assert_eq!(answer.err(), Some(LoadError::Unknown));
    let staging = crate::http::Credential::new(
        KeyChannel::Public,
        EnvKind::Staging,
        secrecy::SecretString::from(super::PUBLIC.to_owned()),
    );
    let answer = loader
        .load(
            &staging,
            Instant::now(),
            now,
            &crate::pg_control::source::LoadProgress::default(),
        )
        .await;
    assert_eq!(
        answer.err(),
        Some(LoadError::Unknown),
        "prefix names staging"
    );
    let core = live.core(&ManualClock::real());
    assert!(matches!(core.lookup(&unknown).await, Lookup::Unknown));

    let pause = format!(
        "UPDATE public.environment SET ingest_paused_at = now(), ingest_pause_reason = 'maintenance', paused_by = '{}' WHERE id = '{}'",
        live.seed.user, live.seed.production
    );
    admin_exec(live.admin(), &pause).await;
    let paused: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT ingest_paused_at FROM public.environment WHERE id = $1")
            .bind(live.seed.production)
            .fetch_one(live.admin())
            .await
            .expect("pause");
    let record = primary(&core, &public()).await;
    assert_eq!(record.ingest_paused_at, paused);
    assert!(paused.is_some());

    let suspend = format!(
        "UPDATE public.backend_key SET suspended_at = now() WHERE id = '{}'",
        live.seed.backend_id
    );
    admin_exec(live.admin(), &suspend).await;
    let key = primary(&core, &backend()).await;
    assert_eq!(key.project_state, ProjectState::Suspended, "410, not 401");
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn a_zone_alias_in_the_project_row_is_read_as_its_canonical_zone() {
    let live = Live::new("Europe/Kiev").await;
    // The second column of `config/timezones.allow` for this alias, as a
    // literal: the expectation must not come from the code under test.
    let canonical = chrono_tz::Europe::Kyiv;
    let clock = ManualClock::real();
    let record = primary(&live.core(&clock), &public()).await;
    let timezone = &record.context.timezone;
    assert_eq!(timezone.timezone, canonical);
    assert!(!record.context.salts.is_empty());
    assert!(
        record
            .context
            .salts
            .iter()
            .all(|salt| salt.timezone == canonical)
    );
    assert!(!salt_rows(&live, canonical.name()).await.is_empty());
    assert!(salt_rows(&live, "Europe/Kiev").await.is_empty());
}

/// Counts writes; there must be none.
#[derive(Debug, Default)]
struct NoWrites(AtomicUsize);

impl JournalWriter for NoWrites {
    async fn write(&self, _: WriteInput) -> Result<WriteOutput, WriteError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(WriteError::unavailable(
            crate::journal::UnavailableReason::NoPrimary,
            crate::journal::Persistence::NotWritten,
        ))
    }
}

/// The record through the router: status and `Retry-After`.
pub(super) async fn answer(record: Resolved, now: DateTime<Utc>) -> (u16, String, usize) {
    let control = Arc::new(FakeControlPlane::new(now, Lookup::Resolved(record)));
    let writer = Arc::new(NoWrites::default());
    let keyring = Keyring::new(
        1,
        vec![Key {
            kid: 1,
            bytes: vec![1; 32].into(),
        }],
    )
    .expect("ring");
    let config = HttpConfig {
        retry_jitter: Arc::new(FixedJitter::Center),
        ..HttpConfig::default()
    };
    let router =
        ingest_router_with_config(writer.clone(), control, keyring, config).expect("router");
    let event = serde_json::json!({"schema_version":1,"event_id":"019a0015-0000-7000-8000-000000000001","name":"purchase","occurred_at":now});
    let request = Request::builder()
        .method("POST")
        .uri(crate::http::EVENTS_PATH)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {}", super::BACKEND))
        .body(Body::from(event.to_string()))
        .expect("request");
    let response = router.oneshot(request).await.expect("response");
    let retry = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    (
        response.status().as_u16(),
        retry,
        writer.0.load(Ordering::SeqCst),
    )
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn a_started_trial_without_its_plan_version_is_a_503_snapshot() {
    let live = Live::new("Europe/Berlin").await;
    let clock = ManualClock::real();
    // With its version the same tenant passes the plan gate and reaches the
    // writer: the 503 below is the plan gate's.
    let whole = primary(&live.core(&clock), &backend()).await;
    assert_eq!(answer(whole, clock.now()).await.2, 1);
    let removed = format!(
        "DELETE FROM public.plan_version WHERE organization_id = '{}'",
        live.seed.organization
    );
    admin_exec(live.admin(), &removed).await;
    let record = primary(&live.core(&clock), &backend()).await;
    assert!(matches!(
        record.plan.state,
        EntitlementState::VersionMissing
    ));
    assert_eq!(
        record.plan.ingest_allowed_from,
        Some(live.seed.trial_started_at)
    );
    assert!(!record.plan.valid(clock.now()));
    assert!(record.context.tariff_versions.is_empty());
    // 503 class 15 s (`cp_snapshot_inconsistent`), not 429 `quota_exceeded`.
    assert_eq!(answer(record, clock.now()).await, (503, "15".to_owned(), 0));
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn immediate_limits_keep_the_current_tariff_and_current_window_credit() {
    let live = Live::new("UTC").await;
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
        .fetch_one(live.admin())
        .await
        .expect("primary now");
    let next_hour: DateTime<Utc> =
        sqlx::query_scalar("SELECT date_trunc('hour',now(),'UTC')+interval '1 hour'")
            .fetch_one(live.admin())
            .await
            .expect("next tariff hour");
    sqlx::query("INSERT INTO public.plan_window_credit(organization_id,window_start,units,actor) VALUES ($1,$2,73,$3)")
        .bind(live.seed.organization).bind(live.seed.trial_started_at).bind("quota fixture")
        .execute(live.admin()).await.expect("window credit");
    sqlx::query("INSERT INTO public.plan_version(organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit) VALUES ($1,2,$2,$3,'trial',200000,100,NULL,4000,10000)")
        .bind(live.seed.organization).bind(next_hour).bind(now)
        .execute(live.admin()).await.expect("immediate upgrade future tariff");
    let core = live.core(&ManualClock::at(now));
    let record = primary(&core, &public()).await;
    let quota = record.plan.quota.as_ref().expect("quota");
    assert_eq!(quota.limits.included_events, 200000);
    assert_eq!(
        quota.limits.window_credit, 73,
        "future tariff row carries zero credit"
    );
    assert_eq!(record.context.cp_version, 1);
    assert_eq!(record.not_after, Some(next_hour));
    // CP populates one window by its own clock; tariff selection may be
    // one second on either side of that hour in the ingestion process.
    let hour: DateTime<Utc> = sqlx::query_scalar("SELECT date_trunc('hour',now(),'UTC')")
        .fetch_one(live.admin())
        .await
        .expect("CP hour");
    sqlx::query("UPDATE public.plan_version SET effective_from=$2,limits_effective_at=$2 WHERE organization_id=$1 AND version=2")
        .bind(live.seed.organization).bind(hour).execute(live.admin()).await.expect("hour boundary");
    for skew in [-1, 1] {
        let record = primary(
            &live.core(&ManualClock::at(hour + Duration::seconds(skew))),
            &public(),
        )
        .await;
        assert_eq!(record.context.cp_version, if skew < 0 { 1 } else { 2 });
        let quota = record
            .plan
            .quota
            .as_ref()
            .expect("window independent of tariff clock");
        assert_eq!(quota.limits.window_credit, 73);
        assert_eq!(quota.start, live.seed.trial_started_at);
    }

    assert_eq!(
        record
            .context
            .tariff_versions
            .iter()
            .filter(|v| v.effective_from <= now)
            .max_by_key(|v| v.effective_from)
            .expect("current tariff")
            .version,
        1
    );
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn immediate_paid_entitlement_precedes_the_tariff_hour_for_active_cancel_and_past_due() {
    let live = Live::new("UTC").await;
    let (now, next_hour): (DateTime<Utc>, DateTime<Utc>) =
        sqlx::query_as("SELECT now(),date_trunc('hour',now(),'UTC')+interval '1 hour'")
            .fetch_one(live.admin())
            .await
            .expect("clock");
    sqlx::query("INSERT INTO public.plan(id,name,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,self_serve) VALUES ('paid-fixture','Paid fixture',1000000,120,150,20000,100000,true)")
        .execute(live.admin()).await.expect("paid catalog");
    sqlx::query("INSERT INTO public.plan_version(organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit) VALUES ($1,2,$2,$3,'paid-fixture',1000000,120,150,20000,100000)")
        .bind(live.seed.organization).bind(next_hour).bind(now).execute(live.admin()).await.expect("immediate paid limits");
    sqlx::query("INSERT INTO public.subscription(organization_id,plan_id,state,current_period_end,cancel_at_period_end) VALUES ($1,'paid-fixture','active',$2,false)")
        .bind(live.seed.organization).bind(now + Duration::days(30)).execute(live.admin()).await.expect("active subscription");
    for (state, cancel, expected_stop) in [
        ("active", false, None),
        ("active", true, Some(now + Duration::days(30))),
        ("past_due", false, Some(now + Duration::days(13))),
    ] {
        sqlx::query("UPDATE public.subscription SET state=$2,cancel_at_period_end=$3,past_due_since=CASE WHEN $2='past_due' THEN $4 ELSE NULL END WHERE organization_id=$1")
            .bind(live.seed.organization).bind(state).bind(cancel).bind(now-Duration::days(1)).execute(live.admin()).await.expect("subscription bounds");
        let record = primary(&live.core(&ManualClock::at(now)), &public()).await;
        assert!(matches!(record.plan.state, EntitlementState::Paid));
        assert!(record.plan.valid(now) && record.plan.allows(now));
        assert_eq!(record.plan.ingest_stops_at, expected_stop);
        assert!(!record.plan.quota.as_ref().expect("paid quota").limits.trial);
        assert_eq!(
            record.context.cp_version, 1,
            "accepted_at still belongs to trial tariff"
        );
        // Actual paid v2 is selected by ingestion at the next tariff hour,
        // while CP's current_version and its populated window still use v1.
        let record = primary(&live.core(&ManualClock::at(next_hour)), &backend()).await;
        assert_eq!(record.context.cp_version, 2);
        assert!(matches!(record.plan.state, EntitlementState::Paid));
        let quota = record
            .plan
            .quota
            .as_ref()
            .expect("paid quota across independent clocks");
        assert!(!quota.limits.trial);
        let cp_window: (DateTime<Utc>, DateTime<Utc>, i64) = sqlx::query_as("SELECT window_start,window_end,window_credit FROM public.organization_plan_view WHERE organization_id=$1 AND window_start IS NOT NULL")
            .bind(live.seed.organization).fetch_one(live.admin()).await.expect("CP window");
        assert_eq!(
            (quota.start, quota.end, quota.limits.window_credit),
            cp_window
        );
        // At the final UTC hour of a month CP still publishes the old
        // window. Its end is exclusive: ingestion must stay closed until
        // the next window is loaded, even though the tariff already rolled.
        let expected_status = if next_hour < cp_window.1 { 202 } else { 503 };
        let harness = crate::http::tests::support::Harness::with(record);
        harness.control.set_now(next_hour);
        harness.writer.journal.clocks.set_utc(next_hour);
        let mut event = crate::http::tests::support::event();
        event["occurred_at"] = serde_json::json!(next_hour);
        let (status, _, body) = harness.send(event).await;
        assert_eq!(status, expected_status, "paid rollover: {body}");
        if expected_status == 503 {
            assert_eq!(body["code"], "temporarily_unavailable");
        }
    }
}

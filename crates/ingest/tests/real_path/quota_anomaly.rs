//! Complete-hour proof and exact, idempotent reports under actual role logins.
use super::fixture::{Ingest, Tenant, control_options, event_id, journal_admin, journal_options};
use super::http::Key;
use super::{event, send};
use chrono::{DateTime, Utc};
use metrilark_ingestion::budget_sampler::{
    AuditThresholds, CycleDelta, CyclePublication, HookError, QuotaRows, SamplerConfig,
    SamplerCycleHook, SamplerTestHooks, SamplerTimings, run_with_test_hooks,
};
use sqlx::{Connection as _, PgConnection, Row as _};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, oneshot};

type Report = (String, String, DateTime<Utc>, Option<DateTime<Utc>>);

struct Accounting {
    quota: Arc<QuotaRows>,
    truncated: Arc<AtomicBool>,
    release: Arc<Semaphore>,
    publication: Arc<Mutex<Option<CyclePublication>>>,
    observers: Arc<Mutex<Vec<Arc<QuotaRows>>>>,
}
impl SamplerCycleHook for Accounting {
    async fn prepare(&self, at: DateTime<Utc>) -> Result<(), HookError> {
        self.quota.prepare(at).await
    }
    async fn apply(
        &self,
        connection: &mut PgConnection,
        delta: &CycleDelta,
    ) -> Result<(), HookError> {
        self.quota.apply(connection, delta).await
    }
    async fn committed(&self, publication: CyclePublication) {
        self.quota.committed(publication).await;
        *self.publication.lock().expect("publication mutex") = Some(publication);
        let observers = self.observers.lock().expect("observer mutex").clone();
        for observer in observers {
            observer.committed(publication).await;
        }
        if publication.truncated() {
            self.truncated.store(true, Ordering::SeqCst);
            self.release
                .acquire()
                .await
                .expect("fixture releases partial cycle")
                .forget();
        }
    }
    // The fixture explicitly invokes reporting while accounting is gated.
    // Publication/proof always comes from the real sampler, never fixture writes.
}

async fn report_count(tenant: &Tenant) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM public.quota_anomaly WHERE project_id=$1")
        .bind(tenant.project)
        .fetch_one(&tenant.admin)
        .await
        .expect("CP anomalies")
}

async fn expect_silent_replay(
    quota: &QuotaRows,
    connection: &mut PgConnection,
    hour: DateTime<Utc>,
    projects: &[uuid::Uuid],
) {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        quota
            .anomaly_for_test(connection)
            .await
            .expect("known journal reporting stream");
        quota.take_events();
        if quota.anomaly_scanned_for_test(hour).await {
            assert_eq!(
                quota.anomaly_queued_for_test(hour, projects).await,
                vec![0; projects.len()],
                "ineligible fixture history must not queue any anomaly"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "detector never evaluated every proven replay hour"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/ingest_real_path.py"]
async fn actual_hourly_detector_reports_each_cp_anomaly_once_after_retry() {
    let tenant = Tenant::new().await;
    let precise = Tenant::new().await;
    let journal = journal_admin().await;
    let ingest = Ingest::start(None).await;
    let id = event_id("anomaly-source");
    let accepted = send(
        &ingest,
        Key::Backend(&tenant.backend_secret),
        event(&id, "purchase"),
    )
    .await;
    assert_eq!(accepted.status, 202, "{}", accepted.body);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let counted:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM journal.event e CROSS JOIN journal.sampler_cursor c WHERE e.event_id=$1 AND (e.txid,e.seq)<=(c.txid,c.seq))")
            .bind(&id).fetch_one(&journal).await.expect("product counted template");
        if counted {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "product sampler did not count accepted row"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    ingest.stop();
    // Coordinate fixture setup within one UTC hour. This does not replace
    // the actual xmin/xmax + drained-cycle completeness proof below.
    loop {
        let minute: i32 = sqlx::query_scalar(
            "SELECT extract(minute FROM clock_timestamp() AT TIME ZONE 'UTC')::integer",
        )
        .fetch_one(&journal)
        .await
        .expect("fixture UTC minute");
        if minute != 59 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let hour:DateTime<Utc>=sqlx::query_scalar("SELECT date_trunc('hour',clock_timestamp() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'-interval '1 hour'")
        .fetch_one(&journal).await.expect("closed UTC hour");
    for target in [&tenant, &precise] {
        sqlx::query("DELETE FROM journal.quota_usage WHERE project_id=$1")
            .bind(target.project)
            .execute(&journal)
            .await
            .expect("replace only own fixture counters");
        let organization: uuid::Uuid =
            sqlx::query_scalar("SELECT organization_id FROM public.project WHERE id=$1")
                .bind(target.project)
                .fetch_one(&target.admin)
                .await
                .expect("organization");
        let billable = if target.project == tenant.project {
            49_999_i64
        } else {
            9_007_199_254_740_993
        };
        let bot = if target.project == tenant.project {
            100_000_i64
        } else {
            27_021_597_764_222_979
        };
        sqlx::query("INSERT INTO journal.quota_usage(organization_id,project_id,env_kind,source_class,bill_class,hour_utc,count) SELECT $1,$2,1,1,b.bill_class,$3::timestamptz-d*interval '1 day',CASE WHEN d=0 AND b.bill_class=1 THEN $4::bigint WHEN d=0 THEN $5::bigint WHEN b.bill_class=1 THEN 7 ELSE 2 END FROM (SELECT generate_series(0,7) AS d UNION ALL SELECT 10) days CROSS JOIN (VALUES(1::smallint),(2::smallint)) b(bill_class)")
            .bind(organization).bind(target.project).bind(hour).bind(billable).bind(bot).execute(&journal).await.expect("genuine daily history and first raw sentinel");
    }
    // Allocate xmin before the two delayed old-hour events. A fresh lag ring
    // would misleadingly read zero; the actual fence must remain unproven.
    let mut held = PgConnection::connect_with(&journal_options("postgres"))
        .await
        .expect("held journal transaction");
    sqlx::query("SET idle_in_transaction_session_timeout='120s'")
        .execute(&mut held)
        .await
        .unwrap();
    sqlx::query("SET transaction_timeout='120s'")
        .execute(&mut held)
        .await
        .unwrap();
    sqlx::query("BEGIN").execute(&mut held).await.unwrap();
    sqlx::query("SELECT pg_current_xact_id()")
        .execute(&mut held)
        .await
        .unwrap();
    sqlx::query("INSERT INTO journal.event(accepted_at,organization_id,project_id,environment_id,env_kind,source_class,bill_class,event_id,generation,analytic_date,tariff_rules_version,schema_version,cleaner_version,payload_format,batch_index,record_bytes,late,clock_skew,has_business_key,payload) SELECT $2::timestamptz+interval '1 minute',e.organization_id,e.project_id,e.environment_id,e.env_kind,e.source_class,1,'anomaly-delayed-'||g,e.generation,e.analytic_date,e.tariff_rules_version,e.schema_version,e.cleaner_version,e.payload_format,e.batch_index,e.record_bytes,e.late,e.clock_skew,e.has_business_key,e.payload FROM journal.event e CROSS JOIN generate_series(1,2) g WHERE e.event_id=$1")
        .bind(&id).bind(hour).execute(&journal).await.expect("two delayed real journal rows");
    let control = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(control_options("cp_ingest"))
        .await
        .expect("actual cp_ingest LOGIN");
    let quota = Arc::new(QuotaRows::new(control.clone()));
    let truncated = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Semaphore::new(0));
    let publication = Arc::new(Mutex::new(None));
    let config = SamplerConfig::new("anomaly-frontier", Some("1099511627776"))
        .unwrap()
        .with_test_overrides(
            SamplerTimings {
                cycle: Duration::from_millis(100),
                key_refresh: Duration::from_secs(1),
                closed_key_every: Duration::from_secs(1),
                audit_every: Duration::from_secs(3600),
            },
            1,
            64 * 1024 * 1024,
            AuditThresholds {
                mismatch_permille: 200,
                min_compare_bytes: 1 << 30,
            },
        )
        .unwrap();
    let (stop, stopped) = oneshot::channel();
    let observers = Arc::new(Mutex::new(Vec::new()));
    let accounting = Accounting {
        quota: quota.clone(),
        truncated: truncated.clone(),
        release: release.clone(),
        publication: publication.clone(),
        observers: observers.clone(),
    };
    let running = tokio::spawn(async move {
        run_with_test_hooks(
            journal_options("budget_sampler"),
            config,
            accounting,
            SamplerTestHooks::default(),
            async {
                let _ = stopped.await;
                "fixture_stop"
            },
            |_| {},
        )
        .await
        .expect("actual sampler accounting");
    });
    let mut connection = PgConnection::connect_with(&journal_options("budget_sampler"))
        .await
        .expect("detector readback session");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if publication.lock().expect("publication mutex").is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no real committed cycle under held horizon"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Drive the entire 24-hour restart replay while this real cycle is
    // incomplete. One call would only inspect an empty oldest hour and miss
    // premature advancement to the populated comparison hour.
    for _ in 0..24 {
        quota
            .anomaly_for_test(&mut connection)
            .await
            .expect("known journal reporting stream");
        assert!(
            quota.take_events().iter().all(|event| !matches!(
                event,
                metrilark_ingestion::budget_sampler::SamplerEvent::QuotaAnomalyChecked { .. }
            )),
            "incomplete real cycle must stop replay, even for empty old hours"
        );
    }
    assert_eq!(
        report_count(&tenant).await,
        0,
        "partial bot mix cannot create an irreversible false alert"
    );
    assert_eq!(
        report_count(&precise).await,
        0,
        "even obvious spikes await proven completeness"
    );
    sqlx::query("ROLLBACK")
        .execute(&mut held)
        .await
        .expect("release actual xmin");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !truncated.load(Ordering::SeqCst) {
        assert!(
            Instant::now() < deadline,
            "one-row cycle did not expose backlog truncation"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Drive the entire 24-hour restart replay while this real cycle is
    // incomplete. One call would only inspect an empty oldest hour and miss
    // premature advancement to the populated comparison hour.
    for _ in 0..24 {
        quota
            .anomaly_for_test(&mut connection)
            .await
            .expect("known journal reporting stream");
        assert!(
            quota.take_events().iter().all(|event| !matches!(
                event,
                metrilark_ingestion::budget_sampler::SamplerEvent::QuotaAnomalyChecked { .. }
            )),
            "incomplete real cycle must stop replay, even for empty old hours"
        );
    }
    assert_eq!(
        report_count(&tenant).await,
        0,
        "the first 50000 units are incomplete and below strict volume threshold"
    );
    release.add_permits(1);
    // One project has raw production plus a seeded staging cell in a baseline
    // hour. Production presence must not hide provenance in another environment.
    sqlx::query("INSERT INTO journal.quota_usage(organization_id,project_id,env_kind,source_class,bill_class,hour_utc,count,seeded) SELECT organization_id,project_id,2,source_class,bill_class,hour_utc,count,true FROM journal.quota_usage WHERE project_id=$1 AND hour_utc=$2::timestamptz-interval '7 days' AND env_kind=1")
        .bind(tenant.project).bind(hour).execute(&journal).await.expect("mixed seeded staging and raw production baseline");
    // The other project's staging-only dates are missing production history,
    // even when raw staging cells could aggregate into plausible zero samples.
    sqlx::query("UPDATE journal.quota_usage SET env_kind=2 WHERE project_id=$1 AND hour_utc BETWEEN $2::timestamptz-interval '7 days' AND $2::timestamptz-interval '1 day'")
        .bind(precise.project).bind(hour).execute(&journal).await.expect("staging-only baseline");
    let ineligible = Arc::new(QuotaRows::new(control.clone()));
    observers.lock().unwrap().push(ineligible.clone());
    expect_silent_replay(
        &ineligible,
        &mut connection,
        hour,
        &[tenant.project, precise.project],
    )
    .await;
    assert_eq!(
        report_count(&tenant).await,
        0,
        "mixed seeded history is silent after complete-hour proof"
    );
    assert_eq!(
        report_count(&precise).await,
        0,
        "staging-only history never becomes zero production history"
    );
    sqlx::query("UPDATE journal.quota_usage SET env_kind=1 WHERE project_id=$1 AND hour_utc BETWEEN $2::timestamptz-interval '7 days' AND $2::timestamptz-interval '1 day'")
        .bind(precise.project).bind(hour).execute(&journal).await.expect("production baseline restored");
    sqlx::query("DELETE FROM journal.quota_usage WHERE project_id=$1 AND hour_utc=$2::timestamptz-interval '7 days' AND env_kind=2")
        .bind(tenant.project).bind(hour).execute(&journal).await.expect("remove own seeded staging baseline");
    // Exhaust the real cp_ingest pool after COMMIT. The detector computes
    // its proven journal page once, and retains that exact evidence on retry.
    let blocked_cp = control.acquire().await.expect("hold actual reporting pool");
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut timed_out = false;
    loop {
        quota.anomaly_for_test(&mut connection).await.unwrap();
        for event in quota.take_events() {
            if let metrilark_ingestion::budget_sampler::SamplerEvent::QuotaAnomalyFailed {
                reason: "timeout",
            } = event
            {
                timed_out = true;
            }
        }
        // A first timeout may have queued only one organization page. Check
        // all three immutable report keys at the exact target hour before
        // changing their source counters, regardless of UUID or UTC rollover.
        if timed_out
            && quota
                .anomaly_queued_for_test(hour, &[tenant.project, precise.project])
                .await
                == vec![1, 2]
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "both projects were not queued before exhausted CP retry"
        );
    }
    assert_eq!(report_count(&tenant).await, 0);
    assert_eq!(report_count(&precise).await, 0);
    sqlx::query("UPDATE journal.quota_usage SET count=count+10000 WHERE project_id=ANY($1::uuid[]) AND hour_utc=$2 AND env_kind=1 AND source_class=1 AND bill_class=1")
        .bind(vec![tenant.project, precise.project]).bind(hour).execute(&journal).await.unwrap();
    drop(blocked_cp);
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        quota
            .anomaly_for_test(&mut connection)
            .await
            .expect("known journal reporting stream");
        if report_count(&tenant).await == 1 && report_count(&precise).await == 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "complete-hour fence or delayed spike was lost: {:?}",
            quota.take_events()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let read = || {
        sqlx::query(
            "SELECT kind,value::text,created_at,notified_at FROM public.quota_anomaly WHERE project_id=$1 AND hour_utc=$2 ORDER BY kind",
        )
    };
    let rows = read()
        .bind(tenant.project)
        .bind(hour)
        .fetch_all(&tenant.admin)
        .await
        .unwrap();
    let original: Vec<Report> = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    assert_eq!(
        (&*original[0].0, &*original[0].1),
        ("billable_spike", "50001")
    );
    assert!(original[0].3.is_none(), "sampler never sends email");
    let exact:String=sqlx::query_scalar("SELECT value::text FROM public.quota_anomaly WHERE project_id=$1 AND kind='billable_spike'")
        .bind(precise.project).fetch_one(&precise.admin).await.unwrap();
    assert_eq!(
        exact, "9007199254740993",
        "actual CP numeric preserves every BIGINT digit"
    );
    // A new detector receives only evidence from actual committed cycles.
    let share: String = sqlx::query_scalar(
        "SELECT value::text FROM public.quota_anomaly WHERE project_id=$1 AND kind='bot_share'",
    )
    .bind(precise.project)
    .fetch_one(&precise.admin)
    .await
    .unwrap();
    assert_eq!(
        share, "0.75",
        "positive bot-share report traverses the actual CP function"
    );
    sqlx::query("UPDATE journal.quota_usage SET count=count-10000 WHERE project_id=ANY($1::uuid[]) AND hour_utc=$2 AND env_kind=1 AND source_class=1 AND bill_class=1")
        .bind(vec![tenant.project, precise.project]).bind(hour).execute(&journal).await.unwrap();
    // A restarted detector inherits no frontier, old snapshot or cursor. Only
    // cycles committed after registration provide its fresh completeness fence.
    let retry = Arc::new(QuotaRows::new(control));
    observers.lock().unwrap().push(retry.clone());
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        // This observer never prepared/applied CP windows: publication mirror
        // evidence is unavailable. Production published() must still check
        // closed hours and deliver the anomaly independently.
        retry
            .published(&mut connection, "anomaly-windowless")
            .await
            .expect("anomaly independent of unavailable mirror windows");
        if retry.take_events().iter().any(|event| {
            matches!(
                event,
                metrilark_ingestion::budget_sampler::SamplerEvent::QuotaAnomalyChecked {
                    reported: 3
                }
            )
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "retry never evaluated the original proven hour"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let rows = read()
        .bind(tenant.project)
        .bind(hour)
        .fetch_all(&tenant.admin)
        .await
        .unwrap();
    let repeated: Vec<Report> = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    assert_eq!(
        repeated, original,
        "CP retry keeps original evidence and timestamps"
    );
    let _ = stop.send(());
    tokio::time::timeout(Duration::from_secs(30), running)
        .await
        .unwrap()
        .unwrap();
    connection.close().await.unwrap();
    for target in [tenant.project, precise.project] {
        sqlx::query("DELETE FROM journal.quota_usage WHERE project_id=$1")
            .bind(target)
            .execute(&journal)
            .await
            .unwrap();
    }
}

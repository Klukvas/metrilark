//! Nightly quota cleanup of 2-35 through the real cp_janitor: mirror windows
//! and notices 62 days old, anomalies and closed window snapshots 13 months
//! old, mirror heartbeats after 7 days, nothing at all while
//! `maintenance_pause` holds `retention` or `all`. The janitor runs at an
//! hour, so each kept row sits one hour inside the cut and each removed one
//! exactly on it.
use super::super::World;
use super::quota_notices::paid_plan;
use chrono::{DateTime, Duration, DurationRound, Months, Utc};
use metrilark_storage::janitor::PgJanitor;
use uuid::Uuid;

fn janitor() -> PgJanitor {
    PgJanitor::new(&super::super::settings("cp_janitor")).expect("janitor")
}

/// More organizations than one key batch (100), so the window sweep has to
/// continue past a COMMIT.
const ORGANIZATIONS: usize = 101;

struct Fixture {
    organizations: Vec<Uuid>,
    projects: Vec<Uuid>,
    flushes: [String; 2],
}

async fn exec(w: &World, sql: &'static str) {
    sqlx::query(sql).execute(&w.db).await.expect(sql);
}

/// Every organization gets a window on the cut and one an hour inside it
/// (states, project rows, notices, anomalies and closed snapshots).
async fn fixture(w: &World, now: DateTime<Utc>) -> Fixture {
    paid_plan(w).await;
    let owner = w.person("q235-retention").await;
    // Each organization needs its owner by COMMIT: both in one statement.
    let sql = "WITH o AS (INSERT INTO public.organization (name,created_by,trial_eligible) SELECT 'Retention '||n,$1,false FROM generate_series(1,$2) n RETURNING id), m AS (INSERT INTO public.membership (organization_id,user_id,role) SELECT id,$1,'owner' FROM o) SELECT id FROM o";
    let organizations: Vec<Uuid> = sqlx::query_scalar(sql)
        .bind(owner.id)
        .bind(ORGANIZATIONS as i32)
        .fetch_all(&w.db)
        .await
        .expect("organizations");
    let sql = "INSERT INTO public.project (organization_id,name,timezone) SELECT o,'Site','UTC' FROM unnest($1::uuid[]) o RETURNING id";
    let projects: Vec<Uuid> = sqlx::query_scalar(sql)
        .bind(&organizations)
        .fetch_all(&w.db)
        .await
        .expect("projects");
    let thirteen = now.checked_sub_months(Months::new(13)).expect("13 months");
    let windows = [
        now - Duration::days(62),
        now - Duration::days(62) + Duration::hours(1),
    ];
    let hours = [thirteen, thirteen + Duration::hours(1)];
    for window in windows {
        let sql = "INSERT INTO public.quota_state (organization_id,window_start,stop_state,seeded_epoch) SELECT o,$2,'{}',1 FROM unnest($1::uuid[]) o";
        let rows = sqlx::query(sql).bind(&organizations).bind(window);
        rows.execute(&w.db).await.expect("states");
        let sql = "INSERT INTO public.quota_state_project (organization_id,window_start,project_id,prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic) SELECT p.organization_id,$2,p.id,5,5,0,0,0,0 FROM public.project p WHERE p.id=ANY($1)";
        let rows = sqlx::query(sql).bind(&projects).bind(window);
        rows.execute(&w.db).await.expect("project rows");
        let sql = "INSERT INTO public.quota_notice (organization_id,window_start,threshold) SELECT o,$2,'80' FROM unnest($1::uuid[]) o";
        let rows = sqlx::query(sql).bind(&organizations).bind(window);
        rows.execute(&w.db).await.expect("notices");
    }
    for at in hours {
        let sql = "INSERT INTO public.quota_anomaly (project_id,hour_utc,kind,value) SELECT p,$2,'bot_share',1 FROM unnest($1::uuid[]) p";
        let rows = sqlx::query(sql).bind(&projects[..3]).bind(at);
        rows.execute(&w.db).await.expect("anomalies");
        let sql = "INSERT INTO public.quota_window_close (organization_id,window_start,window_end,plan_id,included_events,billable_units,over_100) SELECT o,$2-interval '1 month',$2,'q235-paid',1000,10,false FROM unnest($1::uuid[]) o";
        let rows = sqlx::query(sql).bind(&organizations[..3]).bind(at);
        rows.execute(&w.db).await.expect("closed windows");
    }
    let tag = super::super::random_hex();
    let flushes = [format!("q235-old-{tag}"), format!("q235-new-{tag}")];
    for (instance, days) in [(&flushes[0], 8), (&flushes[1], 6)] {
        let sql = "INSERT INTO public.quota_mirror_flush (instance_id,flushed_at) VALUES ($1,now()-$2*interval '1 day')";
        let row = sqlx::query(sql).bind(instance).bind(days);
        row.execute(&w.db).await.expect("heartbeat");
    }
    Fixture {
        organizations,
        projects,
        flushes,
    }
}

/// Rows of the fixture per table: states, project rows, notices, anomalies,
/// closed windows, heartbeats.
async fn counts(w: &World, f: &Fixture) -> [i64; 6] {
    let one = |sql: &'static str, ids: Vec<Uuid>| {
        let db = w.db.clone();
        async move {
            sqlx::query_scalar::<_, i64>(sql)
                .bind(ids)
                .fetch_one(&db)
                .await
                .expect(sql)
        }
    };
    let orgs = f.organizations.clone();
    let projects = f.projects.clone();
    let flushes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.quota_mirror_flush WHERE instance_id=ANY($1)",
    )
    .bind(f.flushes.to_vec())
    .fetch_one(&w.db)
    .await
    .expect("heartbeats");
    [
        one(
            "SELECT count(*) FROM public.quota_state WHERE organization_id=ANY($1)",
            orgs.clone(),
        )
        .await,
        one(
            "SELECT count(*) FROM public.quota_state_project WHERE organization_id=ANY($1)",
            orgs.clone(),
        )
        .await,
        one(
            "SELECT count(*) FROM public.quota_notice WHERE organization_id=ANY($1)",
            orgs.clone(),
        )
        .await,
        one(
            "SELECT count(*) FROM public.quota_anomaly WHERE project_id=ANY($1)",
            projects,
        )
        .await,
        one(
            "SELECT count(*) FROM public.quota_window_close WHERE organization_id=ANY($1)",
            orgs,
        )
        .await,
        flushes,
    ]
}

pub(crate) async fn quota_tables(w: &World) {
    let clock: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
        .fetch_one(&w.db)
        .await
        .expect("server clock");
    let now = clock.duration_trunc(Duration::hours(1)).expect("hour");
    let f = fixture(w, now).await;
    let all = ORGANIZATIONS as i64;
    let before = [2 * all, 2 * all, 2 * all, 6, 6, 2];
    assert_eq!(counts(w, &f).await, before);
    let pauses = [
        (
            "INSERT INTO public.maintenance_pause (job,reason) VALUES ('retention','fixture')",
            "DELETE FROM public.maintenance_pause WHERE job='retention'",
        ),
        (
            "INSERT INTO public.maintenance_pause (job,reason) VALUES ('all','fixture')",
            "DELETE FROM public.maintenance_pause WHERE job='all'",
        ),
    ];
    for (pause, resume) in pauses {
        exec(w, pause).await;
        let paused = janitor().run_at_for_test(now).await.expect("paused run");
        assert!(paused.paused && !paused.ran, "{pause}");
        assert_eq!(counts(w, &f).await, before, "nothing deleted: {pause}");
        exec(w, resume).await;
    }
    let run = janitor().run_at_for_test(now).await.expect("sweep");
    assert!(run.ran && !run.paused);
    assert!(run.quota_windows >= ORGANIZATIONS as u64);
    assert!(run.quota_notices >= ORGANIZATIONS as u64);
    assert!(run.quota_anomalies >= 3 && run.quota_window_closes >= 3);
    assert!(run.quota_mirror_flushes >= 1);
    let after = [all, all, all, 3, 3, 1];
    assert_eq!(
        counts(w, &f).await,
        after,
        "rows on the cut gone, an hour inside it kept"
    );
    let sql = "SELECT count(*) FROM public.quota_state WHERE organization_id=ANY($1) AND window_start<=$2-interval '62 days'";
    let old: i64 = sqlx::query_scalar(sql)
        .bind(&f.organizations)
        .bind(now)
        .fetch_one(&w.db)
        .await
        .expect("old windows");
    assert_eq!(old, 0);
    let again = janitor().run_at_for_test(now).await.expect("repeat");
    let repeated = [
        again.quota_windows,
        again.quota_notices,
        again.quota_anomalies,
        again.quota_window_closes,
    ];
    assert_eq!(repeated, [0; 4], "idempotent");
    assert_eq!(counts(w, &f).await, after);
}

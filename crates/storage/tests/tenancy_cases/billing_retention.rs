//! Nightly billing cleanup of 4-04 through the real cp_janitor: processed
//! webhooks and terminal checkouts after 90 days, finished provider calls
//! after 30, the payment rate window after an hour and idempotency keys after
//! 24 hours (D-8). Pending checkouts, unprocessed webhooks and pending or
//! held provider calls stay at any age, and nothing moves while
//! `maintenance_pause` holds `retention` or `all`. The janitor runs at an
//! hour, so each removed row sits exactly on its cut and each kept one an
//! hour (a minute for the rate window) inside it.
use super::super::World;
use chrono::{DateTime, Duration, DurationRound, Utc};
use metrilark_storage::janitor::PgJanitor;
use uuid::Uuid;

fn janitor() -> PgJanitor {
    PgJanitor::new(&super::super::settings("cp_janitor")).expect("janitor")
}

struct Fixture {
    organizations: Vec<Uuid>,
    tag: String,
}

async fn exec(w: &World, sql: &str, binds: (&Fixture, DateTime<Utc>)) {
    let (f, now) = binds;
    sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(&f.organizations)
        .bind(now)
        .bind(&f.tag)
        .execute(&w.db)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// Three organizations: the first two hold a terminal checkout each (on the
/// cut and an hour inside it), the third a pending one 120 days old.
async fn fixture(w: &World, now: DateTime<Utc>) -> Fixture {
    let owner = w.person("billing-retention").await;
    let sql = "WITH o AS (INSERT INTO public.organization (name,created_by,trial_eligible) SELECT 'Billing retention '||n,$1,false FROM generate_series(1,3) n RETURNING id), m AS (INSERT INTO public.membership (organization_id,user_id,role) SELECT id,$1,'owner' FROM o) SELECT id FROM o";
    let mut organizations: Vec<Uuid> = sqlx::query_scalar(sql)
        .bind(owner.id)
        .fetch_all(&w.db)
        .await
        .expect("organizations");
    organizations.sort();
    let f = Fixture {
        organizations,
        tag: super::super::random_hex(),
    };
    let rows = [
        // Webhooks: processed on the cut, an hour inside it, never processed.
        "INSERT INTO public.webhook_inbox (provider,provider_event_id,received_at,processed_at,payload_hash) VALUES
           ('test','old-'||$3,$2-interval '90 days',$2-interval '90 days',decode(repeat('ab',32),'hex')),
           ('test','new-'||$3,$2-interval '90 days'+interval '1 hour',$2-interval '90 days'+interval '1 hour',decode(repeat('ab',32),'hex')),
           ('test','open-'||$3,$2-interval '200 days',NULL,decode(repeat('ab',32),'hex'))",
        // Checkouts: terminal on the cut, an hour inside it, pending for ages.
        "INSERT INTO public.checkout (organization_id,plan_id,state,provider,error_code,created_at,expires_at,terminal_at) VALUES
           (($1::uuid[])[1],'paid_1m','failed','test','payment_failed',$2-interval '91 days',$2-interval '91 days'+interval '1 hour',$2-interval '90 days'),
           (($1::uuid[])[2],'paid_1m','expired','test',NULL,$2-interval '91 days',$2-interval '91 days'+interval '1 hour',$2-interval '90 days'+interval '1 hour')",
        "INSERT INTO public.checkout (organization_id,plan_id,provider,url,created_at,expires_at) VALUES
           (($1::uuid[])[3],'paid_1m','test','https://provider.test/checkout/'||$3,$2-interval '120 days',$2-interval '120 days'+interval '1 hour')",
        // Provider calls: done and failed on the cut, done an hour inside it,
        // pending and held for ages.
        "INSERT INTO public.provider_outbox (organization_id,kind,provider,provider_ref,state,created_at,done_at) VALUES
           (($1::uuid[])[1],'cancel_now','test','sub_'||$3,'done',$2-interval '31 days',$2-interval '30 days'),
           (($1::uuid[])[1],'resume','test','sub_'||$3,'failed',$2-interval '31 days',$2-interval '30 days'),
           (($1::uuid[])[2],'cancel_now','test','sub_'||$3,'done',$2-interval '31 days',$2-interval '30 days'+interval '1 hour'),
           (($1::uuid[])[2],'resume','test','sub_'||$3,'pending',$2-interval '200 days',NULL),
           (($1::uuid[])[3],'cancel_now','test','sub_'||$3,'held',$2-interval '200 days',NULL)",
        // The payment rate window: on its hour, a minute inside it.
        "INSERT INTO public.billing_rate (organization_id,kind,created_at) VALUES
           (($1::uuid[])[1],'mutation',$2-interval '1 hour'),
           (($1::uuid[])[2],'preview',$2-interval '59 minutes')",
        // Idempotency keys: on the 24 h cut and an hour inside it.
        "INSERT INTO public.billing_idempotency (organization_id,key,operation,request_hash,created_at) VALUES
           (($1::uuid[])[1],gen_random_uuid(),'changePlan',decode(repeat('cd',32),'hex'),$2-interval '24 hours'),
           (($1::uuid[])[2],gen_random_uuid(),'changePlan',decode(repeat('cd',32),'hex'),$2-interval '23 hours')",
    ];
    for sql in rows {
        exec(w, sql, (&f, now)).await;
    }
    f
}

/// Rows of the fixture per table: webhooks, checkouts, provider calls,
/// rate rows, idempotency keys.
async fn counts(w: &World, f: &Fixture) -> [i64; 5] {
    let sql = "SELECT (SELECT count(*) FROM public.webhook_inbox WHERE provider='test' AND provider_event_id LIKE '%-'||$2),
                      (SELECT count(*) FROM public.checkout WHERE organization_id=ANY($1)),
                      (SELECT count(*) FROM public.provider_outbox WHERE organization_id=ANY($1)),
                      (SELECT count(*) FROM public.billing_rate WHERE organization_id=ANY($1)),
                      (SELECT count(*) FROM public.billing_idempotency WHERE organization_id=ANY($1))";
    let row: (i64, i64, i64, i64, i64) = sqlx::query_as(sql)
        .bind(&f.organizations)
        .bind(&f.tag)
        .fetch_one(&w.db)
        .await
        .expect("counts");
    [row.0, row.1, row.2, row.3, row.4]
}

/// What stays: the young or open row of every kind.
async fn kept(w: &World, f: &Fixture) -> Vec<String> {
    let sql = "SELECT 'webhook:'||split_part(provider_event_id,'-',1) FROM public.webhook_inbox WHERE provider='test' AND provider_event_id LIKE '%-'||$2
               UNION ALL SELECT 'checkout:'||state FROM public.checkout WHERE organization_id=ANY($1)
               UNION ALL SELECT 'outbox:'||state FROM public.provider_outbox WHERE organization_id=ANY($1)
               UNION ALL SELECT 'rate:'||kind FROM public.billing_rate WHERE organization_id=ANY($1)
               UNION ALL SELECT 'key:'||(organization_id=($1::uuid[])[2]) FROM public.billing_idempotency WHERE organization_id=ANY($1)
               ORDER BY 1";
    sqlx::query_scalar(sql)
        .bind(&f.organizations)
        .bind(&f.tag)
        .fetch_all(&w.db)
        .await
        .expect("kept rows")
}

pub(crate) async fn billing_tables(w: &World) {
    let clock: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
        .fetch_one(&w.db)
        .await
        .expect("server clock");
    let now = clock.duration_trunc(Duration::hours(1)).expect("hour");
    let f = fixture(w, now).await;
    let before = [3, 3, 5, 2, 2];
    assert_eq!(counts(w, &f).await, before);
    for job in ["retention", "all"] {
        let pause =
            format!("INSERT INTO public.maintenance_pause (job,reason) VALUES ('{job}','fixture')");
        sqlx::query(sqlx::AssertSqlSafe(pause))
            .execute(&w.db)
            .await
            .expect("pause");
        let paused = janitor().run_at_for_test(now).await.expect("paused run");
        assert!(paused.paused && !paused.ran, "{job}");
        assert_eq!(counts(w, &f).await, before, "nothing deleted under {job}");
        let resume = format!("DELETE FROM public.maintenance_pause WHERE job='{job}'");
        sqlx::query(sqlx::AssertSqlSafe(resume))
            .execute(&w.db)
            .await
            .expect("resume");
    }
    let run = janitor().run_at_for_test(now).await.expect("cleanup");
    assert!(run.ran && !run.paused);
    assert!(run.webhook_inbox >= 1 && run.checkouts >= 1);
    assert!(run.provider_outbox >= 2 && run.billing_rate >= 1);
    assert!(run.billing_idempotency >= 1);
    let after = [2, 2, 3, 1, 1];
    assert_eq!(counts(w, &f).await, after, "rows on the cut gone");
    assert_eq!(
        kept(w, &f).await,
        [
            "checkout:expired",
            "checkout:pending",
            "key:true",
            "outbox:done",
            "outbox:held",
            "outbox:pending",
            "rate:preview",
            "webhook:new",
            "webhook:open",
        ]
    );
    let again = janitor().run_at_for_test(now).await.expect("repeat");
    let repeated = [
        again.webhook_inbox,
        again.checkouts,
        again.provider_outbox,
        again.billing_rate,
        again.billing_idempotency,
    ];
    assert_eq!(repeated, [0; 5], "idempotent");
    assert_eq!(counts(w, &f).await, after);
}

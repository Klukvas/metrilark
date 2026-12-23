//! `metrilark usage credit` and `usage correction` (ADR-0004 п. 9, 4-04 D-18)
//! through the real cp_operator_cli identity. The database function writes
//! the adjustment row and its `operator_event`; a credit also adds the window
//! credit that moves the stop point, in the same transaction.
use super::super::{World, role_pool, settings};
use super::quota_notices::{QuotaOrg, quota_org};
use chrono::{DateTime, Duration, Utc};
use metrilark_storage::operator::{PgOperator, UsageAdjustError, UsageCorrection, UsageCredit};
use serde_json::Value;
use uuid::Uuid;

const UNKNOWN: Uuid = Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0000_0414);

fn operator() -> PgOperator {
    PgOperator::new(&settings("cp_operator_cli")).expect("operator")
}

struct Environments {
    production: Uuid,
    staging: Uuid,
}

/// Production in the first project, staging in the second.
async fn environments(w: &World, q: &QuotaOrg) -> Environments {
    let sql = "INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) VALUES ($1,$2,false) RETURNING id";
    let mut ids = [Uuid::nil(); 2];
    for (id, (project, kind)) in ids
        .iter_mut()
        .zip([(q.projects[0], "production"), (q.projects[1], "staging")])
    {
        *id = sqlx::query_scalar(sql)
            .bind(project)
            .bind(kind)
            .fetch_one(&w.db)
            .await
            .expect("environment");
    }
    Environments {
        production: ids[0],
        staging: ids[1],
    }
}

type AdjustmentRow = (
    String,
    String,
    i64,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
    Uuid,
    String,
    String,
    String,
    i32,
);

async fn adjustment(w: &World, id: Uuid) -> AdjustmentRow {
    let sql = "SELECT kind,reason,units,hour_utc,window_start,environment_id,env_kind,source_class,bill_class,tariff_rules_version FROM public.usage_adjustment WHERE id=$1";
    let row = sqlx::query_as(sql).bind(id).fetch_one(&w.db).await;
    row.expect("adjustment row")
}

async fn journal(w: &World, id: Uuid) -> Vec<(String, String, Value)> {
    let sql = "SELECT action,actor_kind,details FROM public.operator_event WHERE target_type='usage_adjustment' AND target_id=$1";
    let rows = sqlx::query_as(sql).bind(id).fetch_all(&w.db).await;
    rows.expect("operator journal")
}

async fn window_credit(w: &World, org: Uuid) -> i64 {
    let sql = "SELECT window_credit FROM public.organization_plan_view WHERE organization_id=$1";
    let credit = sqlx::query_scalar(sql).bind(org).fetch_one(&w.db).await;
    credit.expect("plan view")
}

async fn written(w: &World, org: Uuid) -> (i64, i64) {
    let adjustments = "SELECT count(*) FROM public.usage_adjustment WHERE organization_id=$1";
    let credits = "SELECT count(*) FROM public.plan_window_credit WHERE organization_id=$1";
    let count = |sql: &'static str| async move {
        sqlx::query_scalar::<_, i64>(sql)
            .bind(org)
            .fetch_one(&w.db)
            .await
            .expect(sql)
    };
    (count(adjustments).await, count(credits).await)
}

fn credit(q: &QuotaOrg, units: i64, reason: &str) -> UsageCredit {
    UsageCredit {
        organization: q.org,
        window_start: q.window,
        units,
        reason: reason.into(),
    }
}

fn correction(q: &QuotaOrg, environment: Uuid, units: i64, reason: &str) -> UsageCorrection {
    UsageCorrection {
        organization: q.org,
        environment,
        source_class: "public_browser".into(),
        bill_class: "billable".into(),
        hour: q.window + Duration::hours(1),
        units,
        reason: reason.into(),
    }
}

/// A credit adds the adjustment, its audit and the window credit the view
/// hands to admission; a correction adds only the adjustment and its audit.
pub(crate) async fn credit_and_correction(w: &World) {
    let q = quota_org(w, "s14-adjust", false).await;
    let env = environments(w, &q).await;
    assert_eq!(window_credit(w, q.org).await, 0);

    let id = operator()
        .credit_usage(&credit(&q, 500, "goodwill"))
        .await
        .expect("credit");
    let (kind, reason, units, hour, window, environment, env_kind, source, bill, version) =
        adjustment(w, id).await;
    assert_eq!(
        (kind.as_str(), reason.as_str(), units),
        ("credit", "goodwill", 500)
    );
    assert_eq!(
        (hour, window),
        (None, q.window),
        "a credit belongs to the window"
    );
    assert_eq!(environment, env.production, "the production environment");
    assert_eq!(
        (env_kind.as_str(), source.as_str(), bill.as_str(), version),
        ("production", "public_browser", "billable", 1)
    );
    let entries = journal(w, id).await;
    assert_eq!(entries.len(), 1, "{entries:?}");
    let (action, actor_kind, details) = &entries[0];
    assert_eq!(
        (action.as_str(), actor_kind.as_str()),
        ("usage.credit", "operator")
    );
    assert_eq!(details["units"], 500);
    assert_eq!(details["reason"], "goodwill");
    assert_eq!(window_credit(w, q.org).await, 500, "the stop point moved");

    let id = operator()
        .correct_usage(&correction(&q, env.staging, -3, "duplicate import"))
        .await
        .expect("correction");
    let (kind, reason, units, hour, window, environment, env_kind, ..) = adjustment(w, id).await;
    assert_eq!(
        (kind.as_str(), reason.as_str(), units),
        ("correction", "duplicate import", -3)
    );
    assert_eq!(
        (hour, window),
        (Some(q.window + Duration::hours(1)), q.window)
    );
    assert_eq!((environment, env_kind.as_str()), (env.staging, "staging"));
    let entries = journal(w, id).await;
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].0, "usage.correction");
    assert_eq!(
        window_credit(w, q.org).await,
        500,
        "a correction is no credit"
    );
    assert_eq!(written(w, q.org).await, (2, 1));
}

/// Each refusal names its reason and writes nothing.
pub(crate) async fn refusals(w: &World) {
    let q = quota_org(w, "s14-refusals", false).await;
    let env = environments(w, &q).await;
    let other = quota_org(w, "s14-other", false).await;
    let foreign = environments(w, &other).await;
    let op = operator();
    let refused = [
        op.credit_usage(&credit(&q, 0, "goodwill")).await,
        op.credit_usage(&credit(&q, 5, " ")).await,
        op.credit_usage(&UsageCredit {
            organization: UNKNOWN,
            ..credit(&q, 5, "goodwill")
        })
        .await,
        op.credit_usage(&UsageCredit {
            window_start: q.window + Duration::hours(1),
            ..credit(&q, 5, "goodwill")
        })
        .await,
        op.correct_usage(&correction(&q, env.production, 0, "manual"))
            .await,
        op.correct_usage(&correction(&q, foreign.production, 1, "manual"))
            .await,
        op.correct_usage(&correction(&q, UNKNOWN, 1, "manual"))
            .await,
        op.correct_usage(&UsageCorrection {
            bill_class: "free".into(),
            ..correction(&q, env.production, 1, "manual")
        })
        .await,
        op.correct_usage(&UsageCorrection {
            hour: q.window + Duration::minutes(30),
            ..correction(&q, env.production, 1, "manual")
        })
        .await,
        op.correct_usage(&UsageCorrection {
            hour: q.window - Duration::days(400),
            ..correction(&q, env.production, 1, "manual")
        })
        .await,
    ];
    let codes: Vec<String> = refused
        .into_iter()
        .map(|result| result.expect_err("refused").to_string())
        .collect();
    assert_eq!(
        codes,
        [
            "invalid_input",
            "invalid_input",
            "organization_not_found",
            "window_not_found",
            "invalid_input",
            "environment_not_found",
            "environment_not_found",
            "invalid_input",
            "invalid_input",
            "tariff_version_not_found",
        ]
    );
    assert_eq!(written(w, q.org).await, (0, 0));
    assert_eq!(written(w, other.org).await, (0, 0));
}

/// The other identities may neither call the function nor add a window
/// credit; the operator facade itself refuses to start under them.
pub(crate) async fn only_operator(w: &World) {
    let q = quota_org(w, "s14-roles", false).await;
    let env = environments(w, &q).await;
    for role in ["cp_api", "cp_janitor", "cp_readonly"] {
        assert!(PgOperator::new(&settings(role)).is_err(), "{role}");
        let pool = role_pool(role).await;
        let call = "SELECT public.usage_adjustment_insert('credit','goodwill',$1,$2,'production','public_browser','billable',1,NULL,$3,5,'ci','{}'::jsonb)";
        let call = sqlx::query(call)
            .bind(q.org)
            .bind(env.production)
            .bind(q.window);
        let add = "INSERT INTO public.plan_window_credit (organization_id,window_start,units,actor) VALUES ($1,$2,5,'ci')";
        let add = sqlx::query(add).bind(q.org).bind(q.window);
        for denied in [call.execute(&pool).await, add.execute(&pool).await] {
            match denied {
                Err(sqlx::Error::Database(e)) => assert_eq!(e.code().as_deref(), Some("42501")),
                other => panic!("{role} adjusted usage: {other:?}"),
            }
        }
        pool.close().await;
    }
    assert_eq!(written(w, q.org).await, (0, 0));
}

/// `restore_gap` rows come only from the ledger's own restore: any spelling
/// of that reason is refused for a correction and a credit alike, and the
/// credit's window row rolls back with it.
pub(crate) async fn restore_gap_refused(w: &World) {
    let q = quota_org(w, "s14-restore-gap", false).await;
    let env = environments(w, &q).await;
    let op = operator();
    for reason in ["restore_gap", " Restore_Gap ", "RESTORE_GAP"] {
        let refused = op
            .correct_usage(&correction(&q, env.production, 4, reason))
            .await;
        assert!(
            matches!(refused, Err(UsageAdjustError::RestoreGapRejected)),
            "{reason:?}: {refused:?}"
        );
        let refused = op.credit_usage(&credit(&q, 4, reason)).await;
        assert!(
            matches!(refused, Err(UsageAdjustError::RestoreGapRejected)),
            "{reason:?}: {refused:?}"
        );
    }
    assert_eq!(written(w, q.org).await, (0, 0));
    assert_eq!(window_credit(w, q.org).await, 0);
}

//! Nightly cleanups of 1-05 (ADR-0008 п. 1) through the real cp_janitor:
//! invitee addresses 30 days after closing, expired invitations nobody
//! touched closed first, journals after 13 months.
use super::super::{World, settings};
use chrono::{DateTime, Duration, Months, Utc};
use metrilark_storage::janitor::PgJanitor;
use sqlx::PgPool;
use uuid::Uuid;

fn janitor() -> PgJanitor {
    PgJanitor::new(&settings("cp_janitor")).expect("janitor")
}

async fn server_now(db: &PgPool) -> DateTime<Utc> {
    let now = sqlx::query_scalar("SELECT now()").fetch_one(db).await;
    now.expect("server clock")
}

async fn invitation(w: &World, org: Uuid, state: &str, closed: Option<DateTime<Utc>>) -> Uuid {
    let email = format!("ret105-{}@example.test", super::super::random_hex());
    let sql = "INSERT INTO public.invitation (organization_id,email,email_canonical,role,state,invited_by,closed_at) SELECT $1,$2,$2,'viewer',$3,created_by,$4 FROM public.organization WHERE id=$1 RETURNING id";
    let insert = sqlx::query_scalar(sql)
        .bind(org)
        .bind(email)
        .bind(state)
        .bind(closed);
    insert.fetch_one(&w.db).await.expect("invitation")
}

async fn has_address(db: &PgPool, invitation: Uuid) -> (bool, bool) {
    let sql =
        "SELECT email IS NOT NULL,email_canonical IS NOT NULL FROM public.invitation WHERE id=$1";
    let row = sqlx::query_as(sql).bind(invitation).fetch_one(db).await;
    row.expect("invitation row")
}

/// 29 days after closing the address stays, 31 days after it is gone, for
/// every closed state; a pending invitation keeps it. A second run changes nothing.
pub(crate) async fn invitation_addresses(w: &World) {
    let owner = w.person("ret-owner").await;
    let org = w.organization(&owner).await;
    let now = server_now(&w.db).await;
    let mut kept = vec![invitation(w, org, "pending", None).await];
    let mut scrubbed = Vec::new();
    for state in ["accepted", "expired", "revoked"] {
        kept.push(invitation(w, org, state, Some(now - Duration::days(29))).await);
        scrubbed.push(invitation(w, org, state, Some(now - Duration::days(31))).await);
    }
    for _ in 0..2 {
        let counts = janitor().run_at_for_test(now).await.expect("sweep");
        assert!(counts.ran && !counts.paused);
        assert!(counts.invitation_addresses >= 3);
        for id in &kept {
            assert_eq!(has_address(&w.db, *id).await, (true, true), "kept {id}");
        }
        for id in &scrubbed {
            assert_eq!(
                has_address(&w.db, *id).await,
                (false, false),
                "scrubbed {id}"
            );
        }
    }
}

/// Both ends of the retry window are inclusive; older rows need manual catch-up.
pub(crate) async fn invitation_scrub_window(w: &World) {
    let owner = w.person("ret-window-owner").await;
    let org = w.organization(&owner).await;
    let now = server_now(&w.db).await;
    let microsecond = Duration::microseconds(1);
    let mut cases = Vec::new();
    for state in ["accepted", "expired", "revoked"] {
        for (age, scrub) in [
            (Duration::days(30) - microsecond, false),
            (Duration::days(30), true),
            (Duration::days(90), true),
            (Duration::days(90) + microsecond, false),
        ] {
            let id = invitation(w, org, state, Some(now - age)).await;
            cases.push((id, scrub));
        }
    }
    for _ in 0..2 {
        let result = janitor().run_at_for_test(now).await.expect("window sweep");
        assert!(result.ran && !result.paused);
        assert!(result.invitation_addresses >= 6);
        for (id, scrub) in &cases {
            assert_eq!(has_address(&w.db, *id).await, (!*scrub, !*scrub), "{id}");
        }
    }
}

async fn pending(w: &World, org: Uuid, expires_at: DateTime<Utc>) -> Uuid {
    let email = format!("exp105-{}@example.test", super::super::random_hex());
    let sql = "INSERT INTO public.invitation (organization_id,email,email_canonical,role,invited_by,expires_at) SELECT $1,$2,$2,'viewer',created_by,$3 FROM public.organization WHERE id=$1 RETURNING id";
    let insert = sqlx::query_scalar(sql)
        .bind(org)
        .bind(email)
        .bind(expires_at);
    insert.fetch_one(&w.db).await.expect("pending invitation")
}

/// State, `closed_at` and whether both address columns are still there.
async fn closing(db: &PgPool, invitation: Uuid) -> (String, Option<DateTime<Utc>>, bool) {
    let sql = "SELECT state,closed_at,email IS NOT NULL AND email_canonical IS NOT NULL FROM public.invitation WHERE id=$1";
    let row = sqlx::query_as(sql).bind(invitation).fetch_one(db).await;
    row.expect("invitation row")
}

async fn set_pause(db: &PgPool, on: bool) {
    let sql = if on {
        "INSERT INTO public.maintenance_pause (job,reason) VALUES ('retention','fixture')"
    } else {
        "DELETE FROM public.maintenance_pause WHERE job='retention'"
    };
    sqlx::query(sql).execute(db).await.expect("pause");
}

/// Pending invitations no tenancy write touched. A pause leaves them pending.
/// The first pass, two days in the past so the scrub cutoff precedes both
/// closings, closes the expired ones as the tenancy write does (`expired`,
/// `closed_at = expires_at`) and keeps every address; the next pass scrubs the
/// one closed 31 days ago. One expired yesterday keeps its address, a live one
/// stays pending, and a repeat changes nothing.
pub(crate) async fn invitation_expiry(w: &World) {
    let owner = w.person("ret-expiry").await;
    let org = w.organization(&owner).await;
    let now = server_now(&w.db).await;
    let (long_ago, yesterday) = (now - Duration::days(31), now - Duration::days(1));
    let old = pending(w, org, long_ago).await;
    let recent = pending(w, org, yesterday).await;
    let live = pending(w, org, now + Duration::days(1)).await;
    set_pause(&w.db, true).await;
    let paused = janitor().run_at_for_test(now).await.expect("paused run");
    assert!(paused.paused && !paused.ran);
    assert_eq!(closing(&w.db, old).await, ("pending".into(), None, true));
    set_pause(&w.db, false).await;
    let first = janitor().run_at_for_test(now - Duration::days(2)).await;
    assert!(first.expect("close pass").expired_invitations >= 2);
    let closed_old = ("expired".to_string(), Some(long_ago), true);
    assert_eq!(closing(&w.db, old).await, closed_old);
    let closed_recent = ("expired".to_string(), Some(yesterday), true);
    assert_eq!(closing(&w.db, recent).await, closed_recent);
    for _ in 0..2 {
        let counts = janitor().run_at_for_test(now).await.expect("scrub pass");
        assert!(counts.ran && !counts.paused);
        assert_eq!(counts.expired_invitations, 0, "idempotent");
        let scrubbed = ("expired".to_string(), Some(long_ago), false);
        assert_eq!(closing(&w.db, old).await, scrubbed);
        assert_eq!(closing(&w.db, recent).await, closed_recent);
        assert_eq!(closing(&w.db, live).await, ("pending".into(), None, true));
    }
}

async fn old_rows(w: &World, at: DateTime<Utc>, org: Uuid, user: Uuid, n: i32) {
    let journals = [
        "INSERT INTO public.audit_event (organization_id,actor_kind,action,target_type,at) SELECT $1,'system','organization.renamed','organization',$2 FROM generate_series(1,$3)",
        "INSERT INTO public.operator_event (actor_kind,action,target_type,target_id,at) SELECT 'operator','auth.revoke_user','user',$1,$2 FROM generate_series(1,$3)",
        "INSERT INTO public.account_event (user_id,action,hour_utc,at) SELECT $1,'logout',date_trunc('hour',$2),$2 FROM generate_series(1,$3)",
    ];
    for (index, sql) in journals.into_iter().enumerate() {
        let target = if index == 0 { org } else { user };
        let insert = sqlx::query(sql).bind(target).bind(at).bind(n);
        insert.execute(&w.db).await.expect("journal rows");
    }
}

/// Rows of the three journals at `at`: audit by organization, the two others by user.
async fn journal_rows(db: &PgPool, org: Uuid, user: Uuid, at: DateTime<Utc>) -> [i64; 3] {
    let audit = "SELECT count(*) FROM public.audit_event WHERE organization_id=$1 AND at=$2";
    let operator = "SELECT count(*) FROM public.operator_event WHERE target_id=$1 AND at=$2";
    let account = "SELECT count(*) FROM public.account_event WHERE user_id=$1 AND at=$2";
    let mut counts = [0; 3];
    for (slot, (sql, id)) in
        counts
            .iter_mut()
            .zip([(audit, org), (operator, user), (account, user)])
    {
        let count = sqlx::query_scalar(sql)
            .bind(id)
            .bind(at)
            .fetch_one(db)
            .await;
        *slot = count.expect("journal count");
    }
    counts
}

/// 13 months and a day ago is deleted in batches, 13 months less a day stays;
/// a pause (`all` here, `retention` in the 1-04 cases) stops the run first.
pub(crate) async fn journals(w: &World) {
    let owner = w.person("ret-journal").await;
    let org = w.organization(&owner).await;
    let now = server_now(&w.db).await;
    let edge = now.checked_sub_months(Months::new(13)).expect("13 months");
    let (old, recent) = (edge - Duration::days(1), edge + Duration::days(1));
    // More than two batches of 500, so the sweep has to continue past a COMMIT.
    old_rows(w, old, org, owner.id, 1201).await;
    old_rows(w, recent, org, owner.id, 2).await;
    let pause = "INSERT INTO public.maintenance_pause (job,reason) VALUES ('all','fixture')";
    sqlx::query(pause).execute(&w.db).await.expect("pause");
    let paused = janitor().run_at_for_test(now).await.expect("paused run");
    assert!(paused.paused && !paused.ran);
    assert_eq!(journal_rows(&w.db, org, owner.id, old).await, [1201; 3]);
    let resume = "DELETE FROM public.maintenance_pause WHERE job='all'";
    sqlx::query(resume).execute(&w.db).await.expect("resume");
    let counts = janitor().run_at_for_test(now).await.expect("sweep");
    assert!(counts.ran);
    assert!(counts.audit_events >= 1201 && counts.operator_events >= 1201);
    assert!(counts.account_events >= 1201);
    assert_eq!(journal_rows(&w.db, org, owner.id, old).await, [0; 3]);
    assert_eq!(journal_rows(&w.db, org, owner.id, recent).await, [2; 3]);
    let again = janitor().run_at_for_test(now).await.expect("repeat");
    let repeated = [
        again.audit_events,
        again.operator_events,
        again.account_events,
    ];
    assert_eq!(repeated, [0; 3], "idempotent");
    assert_eq!(journal_rows(&w.db, org, owner.id, recent).await, [2; 3]);
}

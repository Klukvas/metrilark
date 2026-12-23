use super::*;
pub(super) async fn terminal_variants(db: &PgPool) {
    let janitor = PgJanitor::new(&settings("cp_janitor")).expect("janitor");
    let request:Uuid=sqlx::query_scalar("INSERT INTO public.registration_request(email,email_canonical) VALUES('storage104-retention@example.test','storage104-retention@example.test') RETURNING id").fetch_one(db).await.expect("request");
    for (initial, terminal) in [
        ("cancelled", "cancelled"),
        ("failed", "failed"),
        ("pending", "sent"),
        ("pending", "failed"),
        ("pending", "cancelled"),
    ] {
        let id:Uuid=sqlx::query_scalar("INSERT INTO public.notification_outbox(kind,registration_request_id,recipient,recipient_limit_hmac,state,created_at) VALUES('registration',$1,'storage104-retention@example.test',$2,$3,now()-interval '60 days') RETURNING id").bind(request).bind([9u8;32].as_slice()).bind(initial).fetch_one(db).await.expect("initial state");
        if initial == "pending" {
            sqlx::query("UPDATE public.notification_outbox SET state=$2 WHERE id=$1")
                .bind(id)
                .bind(terminal)
                .execute(db)
                .await
                .expect("late terminal");
        }
        let at: DateTime<Utc> =
            sqlx::query_scalar("SELECT terminal_at FROM public.notification_outbox WHERE id=$1")
                .bind(id)
                .fetch_one(db)
                .await
                .expect("observed server terminal");
        janitor
            .run_at_for_test(at + Duration::hours(48) - Duration::seconds(1))
            .await
            .expect("47:59:59");
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.notification_outbox WHERE id=$1 AND recipient IS NULL)").bind(id).fetch_one(db).await.expect("preserved");
        assert!(exists);
        janitor
            .run_at_for_test(at + Duration::hours(48))
            .await
            .expect("48:00:00");
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM public.notification_outbox WHERE id=$1)",
        )
        .bind(id)
        .fetch_one(db)
        .await
        .expect("removed");
        assert!(!exists);
    }
}
pub(super) async fn nightly_retry(db: &PgPool) {
    let janitor = PgJanitor::new(&settings("cp_janitor")).expect("janitor");
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
        .fetch_one(db)
        .await
        .expect("server clock");
    let request:Uuid=sqlx::query_scalar("INSERT INTO public.registration_request(email,email_canonical,expires_at) VALUES('storage104-offnight@example.test','storage104-offnight@example.test',now()-interval '1 second') RETURNING id").fetch_one(db).await.expect("offnight expired request");
    let outbox:Uuid=sqlx::query_scalar("INSERT INTO public.notification_outbox(kind,registration_request_id,recipient,recipient_limit_hmac) VALUES('registration',$1,'storage104-offnight@example.test',$2) RETURNING id").bind(request).bind([6u8;32].as_slice()).fetch_one(db).await.expect("offnight outbox");
    let outside = now + Duration::hours(48);
    let outside = if chrono::Timelike::hour(&outside) == 3 {
        outside + Duration::hours(1)
    } else {
        outside
    };
    let result = janitor
        .run_due_at_for_test(outside)
        .await
        .expect("offnight expiry");
    assert!(!result.ran);
    assert!(result.expired_requests > 0);
    let scrubbed:bool=sqlx::query_scalar("SELECT email IS NULL AND email_canonical IS NULL FROM public.registration_request WHERE id=$1").bind(request).fetch_one(db).await.expect("offnight source scrubbed");
    assert!(scrubbed);
    let retained:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.notification_outbox WHERE id=$1 AND state='cancelled' AND recipient IS NULL)").bind(outbox).fetch_one(db).await.expect("no physical GC outside night");
    assert!(retained);
    let night = now
        .date_naive()
        .and_hms_opt(3, 0, 0)
        .expect("night")
        .and_utc();
    assert!(
        !janitor
            .run_due_at_for_test(night - Duration::seconds(1))
            .await
            .expect("before window")
            .ran
    );
    sqlx::query("INSERT INTO public.maintenance_pause(job,reason) VALUES('retention','fixture')")
        .execute(db)
        .await
        .expect("pause");
    assert!(
        janitor
            .run_due_at_for_test(night)
            .await
            .expect("pause")
            .paused
    );
    sqlx::query("DELETE FROM public.maintenance_pause WHERE job='retention'")
        .execute(db)
        .await
        .expect("resume");
    sqlx::query("REVOKE DELETE ON public.email_suppression FROM cp_janitor")
        .execute(db)
        .await
        .expect("inject failure");
    let failed = janitor
        .run_due_at_for_test(night + Duration::minutes(1))
        .await;
    sqlx::query("GRANT DELETE ON public.email_suppression TO cp_janitor")
        .execute(db)
        .await
        .expect("restore exact grant");
    assert!(failed.is_err());
    assert!(
        janitor
            .run_due_at_for_test(night + Duration::minutes(2))
            .await
            .expect("retry")
            .ran
    );
    assert!(
        !janitor
            .run_due_at_for_test(night + Duration::minutes(3))
            .await
            .expect("one per date")
            .ran
    );
    assert!(
        !janitor
            .run_due_at_for_test(night + Duration::hours(1))
            .await
            .expect("after window")
            .ran
    );
}

use super::*;

pub(super) async fn concurrent_success_can_leave_one_failure(auth: &PgAuth, db: &PgPool) {
    for stepup_success in [false, true] {
        for stepup_failure in [false, true] {
            let address = email("reset-generation");
            let (view, session) = signup(auth, db, &address).await;
            sqlx::query("UPDATE public.\"user\" SET failed_streak=99 WHERE id=$1")
                .bind(view.user.id)
                .execute(db)
                .await
                .expect("owned fixture");
            let success_candidate = auth
                .password_candidate(&address)
                .await
                .expect("owned fixture")
                .expect("owned fixture");
            let mut lock = db.begin().await.expect("owned fixture");
            sqlx::query("SELECT id FROM public.\"user\" WHERE id=$1 FOR UPDATE")
                .bind(view.user.id)
                .execute(&mut *lock)
                .await
                .expect("owned fixture");
            let successful_auth = auth.clone();
            let successful_session = session.clone();
            let new = new_session();
            let successful_new = new.clone();
            let success = tokio::spawn(async move {
                if stepup_success {
                    assert!(
                        successful_auth
                            .reauthenticate(
                                &successful_session.digest,
                                &success_candidate,
                                true,
                                None,
                                [0; 32],
                            )
                            .await
                            .expect("owned fixture")
                    );
                } else {
                    assert!(
                        successful_auth
                            .finish_login(
                                &success_candidate,
                                true,
                                None,
                                &successful_new,
                                None,
                                [0; 32],
                            )
                            .await
                            .expect("owned fixture")
                            .is_some()
                    );
                }
            });
            // Observe the real lock wait: success BEGIN is necessarily older
            // than the candidate clock below. Sleeps cannot establish this order.
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                loop {
                    let waiting: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE wait_event_type='Lock' AND query LIKE '/*cp:auth_user_lock*/%')",
                    ).fetch_one(db).await.expect("owned fixture");
                    if waiting { break; }
                    tokio::task::yield_now().await;
                }
            }).await.expect("successful transaction waiting for user lock");
            let miss = auth
                .password_candidate(&address)
                .await
                .expect("owned fixture")
                .expect("owned fixture");
            lock.rollback().await.expect("owned fixture");
            success.await.expect("owned fixture");
            if !stepup_success {
                // A revoked session must retain the reset marker too.
                sqlx::query("UPDATE public.auth_session SET revoked_at=clock_timestamp(),revoke_reason='logout' WHERE id_hash=$1")
                    .bind(new.digest.as_bytes().as_slice()).execute(db).await.expect("owned fixture");
            }
            record(auth, &session, &miss, stepup_failure).await;
            let streak: i32 =
                sqlx::query_scalar("SELECT failed_streak FROM public.\"user\" WHERE id=$1")
                    .bind(view.user.id)
                    .fetch_one(db)
                    .await
                    .expect("owned fixture");
            assert_eq!(
                streak, 1,
                "stepup_success={stepup_success} stepup_failure={stepup_failure}"
            );
            let disabled: bool = sqlx::query_scalar("SELECT disabled_at IS NOT NULL FROM public.authenticator WHERE user_id=$1 AND kind='password'")
                .bind(view.user.id).fetch_one(db).await.expect("owned fixture");
            assert!(!disabled);
            // This documented overlap is permitted by transaction now(). A
            // later genuine miss must still count despite the prior success.
            let next = auth
                .password_candidate(&address)
                .await
                .expect("owned fixture")
                .expect("owned fixture");
            record(auth, &session, &next, stepup_failure).await;
            let streak: i32 =
                sqlx::query_scalar("SELECT failed_streak FROM public.\"user\" WHERE id=$1")
                    .bind(view.user.id)
                    .fetch_one(db)
                    .await
                    .expect("owned fixture");
            assert_eq!(streak, 2);
            let count: i64 = sqlx::query_scalar("SELECT sum(count)::bigint FROM public.account_event WHERE user_id=$1 AND action=$2")
                .bind(view.user.id).bind(if stepup_failure { "reauth.failed" } else { "login.failed" })
                .fetch_one(db).await.expect("owned fixture");
            assert_eq!(count, 2, "audit records both real attempts");
        }
    }
}

async fn record(
    auth: &PgAuth,
    session: &NewSession,
    miss: &metrilark_storage::auth::PasswordCandidate,
    stepup: bool,
) {
    if stepup {
        assert!(
            !auth
                .reauthenticate(&session.digest, miss, false, None, [0; 32])
                .await
                .expect("owned fixture")
        );
    } else {
        assert!(
            auth.finish_login(miss, false, None, &new_session(), None, [0; 32])
                .await
                .expect("owned fixture")
                .is_none()
        );
    }
}

pub(super) async fn completed_success_preserves_reset(auth: &PgAuth, db: &PgPool) {
    ordered_resets(auth, db, false).await;
}

pub(super) async fn success_after_recorded_failure_resets(auth: &PgAuth, db: &PgPool) {
    ordered_resets(auth, db, true).await;
}

async fn ordered_resets(auth: &PgAuth, db: &PgPool, failure_first: bool) {
    for stepup_success in [false, true] {
        for stepup_failure in [false, true] {
            let address = email("ordered-reset");
            let (view, session) = signup(auth, db, &address).await;
            sqlx::query("UPDATE public.user SET failed_streak=98 WHERE id=$1")
                .bind(view.user.id)
                .execute(db)
                .await
                .expect("owned fixture");
            let miss = auth
                .password_candidate(&address)
                .await
                .expect("owned fixture")
                .expect("enabled");
            if failure_first {
                record(auth, &session, &miss, stepup_failure).await;
                assert_eq!(
                    streak(db, view.user.id).await,
                    99,
                    "a miss without success counts"
                );
            }
            let candidate = auth
                .password_candidate(&address)
                .await
                .expect("owned fixture")
                .expect("enabled");
            let new = new_session();
            if stepup_success {
                assert!(
                    auth.reauthenticate(&session.digest, &candidate, true, None, [0; 32])
                        .await
                        .expect("owned fixture")
                );
            } else {
                assert!(
                    auth.finish_login(&candidate, true, None, &new, None, [0; 32])
                        .await
                        .expect("owned fixture")
                        .is_some()
                );
                // Revocation must not erase the completed reset marker.
                auth.logout(&new.digest).await.expect("owned fixture");
            }
            assert_eq!(streak(db, view.user.id).await, 0);
            if !failure_first {
                record(auth, &session, &miss, stepup_failure).await;
                assert_eq!(
                    streak(db, view.user.id).await,
                    0,
                    "completed success must survive delayed failure: stepup_success={stepup_success} stepup_failure={stepup_failure}"
                );
            }
            let count: i64 = sqlx::query_scalar("SELECT sum(count)::bigint FROM public.account_event WHERE user_id=$1 AND action=$2")
                .bind(view.user.id).bind(if stepup_failure { "reauth.failed" } else { "login.failed" })
                .fetch_one(db).await.expect("owned fixture");
            assert_eq!(count, 1, "audit retains the attempt in either order");
        }
    }
}

async fn streak(db: &PgPool, user_id: Uuid) -> i32 {
    sqlx::query_scalar("SELECT failed_streak FROM public.user WHERE id=$1")
        .bind(user_id)
        .fetch_one(db)
        .await
        .expect("owned fixture")
}

pub(super) async fn failures_without_success_reach_threshold(auth: &PgAuth, db: &PgPool) {
    for stepup_failure in [false, true] {
        let address = email("no-reset-threshold");
        let (view, session) = signup(auth, db, &address).await;
        for expected in 1..=100 {
            let miss = auth
                .password_candidate(&address)
                .await
                .expect("owned fixture")
                .expect("enabled before threshold");
            record(auth, &session, &miss, stepup_failure).await;
            assert_eq!(streak(db, view.user.id).await, expected);
            let disabled: bool = sqlx::query_scalar("SELECT disabled_at IS NOT NULL FROM public.authenticator WHERE user_id=$1 AND kind='password'")
                .bind(view.user.id).fetch_one(db).await.expect("owned fixture");
            assert_eq!(disabled, expected == 100);
        }
        assert!(
            auth.password_candidate(&address)
                .await
                .expect("owned fixture")
                .is_none()
        );
        let count: i64 = sqlx::query_scalar(
            "SELECT sum(count)::bigint FROM public.account_event WHERE user_id=$1 AND action=$2",
        )
        .bind(view.user.id)
        .bind(if stepup_failure {
            "reauth.failed"
        } else {
            "login.failed"
        })
        .fetch_one(db)
        .await
        .expect("owned fixture");
        assert_eq!(count, 100);
        let notices: i64 = sqlx::query_scalar("SELECT count(*) FROM public.notification_outbox WHERE user_id=$1 AND kind='password.disabled'")
            .bind(view.user.id).fetch_one(db).await.expect("owned fixture");
        assert_eq!(notices, 1);
        // This test runs after the auth suite's mail cleanup. Its notices must
        // not be picked ahead of the next suite's invitation by the shared worker.
        let cancelled = sqlx::query("UPDATE public.notification_outbox SET state='cancelled' WHERE user_id=$1 AND kind='password.disabled' AND state='pending'")
            .bind(view.user.id).execute(db).await.expect("cancel owned notice");
        assert_eq!(cancelled.rows_affected(), 1);
    }
}

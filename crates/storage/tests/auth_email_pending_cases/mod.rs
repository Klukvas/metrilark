//! Accepted email-change requests are observable independently of token issuance.
use super::*;

async fn assert_pending(auth: &PgAuth, session: &NewSession, expected: bool) {
    let view = auth
        .session(&session.digest, false)
        .await
        .expect("session query")
        .expect("live session");
    assert_eq!(view.user.email_change_pending, expected, "getMe/getSession");
    let updated = auth
        .update_name(&session.digest, Some("Pending test"))
        .await
        .expect("name update");
    assert_eq!(updated.email_change_pending, expected, "updateMe");
}

fn sender() -> PgMail {
    PgMail::new(
        &settings("cp_api"),
        MailConfig {
            host: "127.0.0.1".into(),
            port: std::env::var("METRILARK_AUTH_TEST_SMTP_PORT")
                .expect("dedicated SMTP port")
                .parse()
                .expect("SMTP port number"),
            from: "robot@example.test".into(),
            origin: "https://dashboard.example.test".into(),
            starttls: false,
            env: None,
            credentials: None,
            google: false,
        },
        keys(),
    )
    .expect("mail worker")
}

async fn outbox(db: &PgPool, user: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT n.id FROM public.notification_outbox n JOIN public.user u ON u.id=n.user_id WHERE n.user_id=$1 AND n.kind='email_change.confirm' AND n.email_change_seq=u.email_change_seq")
        .bind(user).fetch_one(db).await.expect("current generation outbox")
}

async fn age_request(db: &PgPool, outbox: Uuid) {
    sqlx::query(
        "UPDATE public.notification_outbox SET created_at=now()-interval '61 minutes' WHERE id=$1",
    )
    .bind(outbox)
    .execute(db)
    .await
    .expect("age accepted request");
}

async fn cancel(auth: &PgAuth, session: &NewSession) {
    auth.cancel_email_change(&session.digest)
        .await
        .expect("cancel email change");
    assert_pending(auth, session, false).await;
}

async fn fixture_token(db: &PgPool, outbox: Uuid) -> RawToken {
    let token = RawToken::generate().expect("fixture token");
    // The worker stores only the digest; preserve its outbox association.
    let updated = sqlx::query("UPDATE public.one_time_token SET token_hash=$2 WHERE outbox_id=$1 AND kind='email_change' AND consumed_at IS NULL")
        .bind(outbox).bind(token.digest().as_bytes().as_slice()).execute(db).await.expect("fixture token digest");
    assert_eq!(updated.rows_affected(), 1);
    token
}

pub(super) async fn lifecycle(auth: &PgAuth, db: &PgPool) {
    request_windows(auth, db).await;
    let sender = sender();
    for outcome in [
        "cancel_before_worker",
        "cancel_after_send",
        "confirm",
        "confirm_conflict",
        "expire_before_worker",
        "expire",
        "delayed_worker",
        "delayed_consumed",
        "stale_generation",
        "password",
        "recovery",
    ] {
        let address = email(outcome);
        let (view, current) = signup(auth, db, &address).await;
        stepup(auth, &current, &address).await;
        assert_pending(auth, &current, false).await;
        let target = email("pending-target");
        auth.request_email_change(&current.digest, &target, keys().limit_mac(target.limit()))
            .await
            .expect("request email change");
        let outbox = outbox(db, view.user.id).await;
        assert_pending(auth, &current, true).await;
        if outcome == "cancel_before_worker" {
            cancel(auth, &current).await;
            assert_eq!(
                sender.poll().await.expect("cancelled queue"),
                MailPoll::Idle
            );
            let tokens: i64 =
                sqlx::query_scalar("SELECT count(*) FROM public.one_time_token WHERE outbox_id=$1")
                    .bind(outbox)
                    .fetch_one(db)
                    .await
                    .expect("no token issued");
            assert_eq!(tokens, 0);
            continue;
        }
        if outcome == "expire_before_worker" {
            age_request(db, outbox).await;
            assert_pending(auth, &current, false).await;
            cancel(auth, &current).await;
            continue;
        }
        if matches!(outcome, "delayed_worker" | "delayed_consumed") {
            sqlx::query("UPDATE public.notification_outbox SET created_at=now()-interval '5 minutes' WHERE id=$1")
                .bind(outbox).execute(db).await.expect("delay worker");
        }
        assert_eq!(
            sender.poll().await.expect("send confirmation"),
            MailPoll::Sent
        );
        assert_pending(auth, &current, true).await;
        if outcome == "delayed_worker" {
            let capped: bool = sqlx::query_scalar("SELECT bool_and(t.expires_at=n.created_at+interval '1 hour') FROM public.one_time_token t JOIN public.notification_outbox n ON n.id=t.outbox_id WHERE n.id=$1")
                .bind(outbox).fetch_one(db).await.expect("request deadline");
            assert!(
                capped,
                "delayed token must expire one hour after acceptance"
            );
        }
        match outcome {
            "cancel_after_send" => cancel(auth, &current).await,
            "confirm" | "confirm_conflict" => {
                let token = fixture_token(db, outbox).await;
                if outcome == "confirm_conflict" {
                    signup(auth, db, &target).await;
                }
                let rotated = new_session();
                let confirmed = auth
                    .confirm_email_change(&token.digest(), Some(&current.digest), &rotated, [0; 32])
                    .await;
                if outcome == "confirm_conflict" {
                    assert!(matches!(confirmed, Err(AuthError::AlreadyExists)));
                    assert_pending(auth, &current, false).await;
                } else {
                    let confirmed = confirmed
                        .expect("confirm email change")
                        .expect("rotated session");
                    assert!(!confirmed.user.email_change_pending);
                    assert_pending(auth, &rotated, false).await;
                }
            }
            "password" => {
                let rotated = new_session();
                let changed = auth
                    .change_password(
                        &current.digest,
                        &password(),
                        &rotated,
                        [0; 32],
                        metrilark_storage::auth::GoogleLink::Remove,
                    )
                    .await
                    .expect("change password");
                assert!(changed.user.email_change_pending);
                assert_pending(auth, &rotated, true).await;
                age_request(db, outbox).await;
                assert_pending(auth, &rotated, false).await;
            }
            "recovery" => {
                let token = RawToken::generate().expect("recovery fixture token");
                sqlx::query("INSERT INTO public.one_time_token(kind,user_id,token_hash,expires_at) VALUES('recovery',$1,$2,now()+interval '30 minutes')")
                    .bind(view.user.id).bind(token.digest().as_bytes().as_slice()).execute(db).await.expect("recovery token");
                let rotated = new_session();
                let recovered = auth
                    .confirm_recovery(&token.digest(), &password(), &rotated, [0; 32])
                    .await
                    .expect("recover");
                assert!(!recovered.user.email_change_pending);
                assert_pending(auth, &rotated, false).await;
            }
            "expire" | "delayed_worker" => {
                sqlx::query("UPDATE public.one_time_token SET expires_at=now()-interval '1 second' WHERE outbox_id=$1")
                    .bind(outbox).execute(db).await.expect("expire token");
                // Before the first hour ends, the accepted request still counts.
                assert_pending(auth, &current, true).await;
                age_request(db, outbox).await;
                assert_pending(auth, &current, false).await;
            }
            "delayed_consumed" => {
                sqlx::query("UPDATE public.one_time_token SET consumed_at=now(),new_email=NULL,new_email_canonical=NULL WHERE outbox_id=$1")
                    .bind(outbox).execute(db).await.expect("consume delayed token");
                assert_pending(auth, &current, true).await;
                age_request(db, outbox).await;
                assert_pending(auth, &current, false).await;
            }
            "stale_generation" => {
                sqlx::query(
                    "UPDATE public.user SET email_change_seq=email_change_seq+1 WHERE id=$1",
                )
                .bind(view.user.id)
                .execute(db)
                .await
                .expect("advance generation");
                assert_pending(auth, &current, false).await;
            }
            _ => unreachable!(),
        }
        // Confirmation queues a notice; keep the next worker poll isolated.
        sqlx::query("UPDATE public.notification_outbox SET state='cancelled' WHERE user_id=$1 AND state IN ('pending','deferred','sending')")
            .bind(view.user.id).execute(db).await.expect("isolate mail queue");
    }
    all_outbox_states(auth, db).await;
}

async fn request_windows(auth: &PgAuth, db: &PgPool) {
    for reason in ["free", "taken", "hourly_budget", "daily_budget"] {
        let address = email(reason);
        let (view, current) = signup(auth, db, &address).await;
        stepup(auth, &current, &address).await;
        let target = email("suppressed-target");
        if reason == "taken" {
            signup(auth, db, &target).await;
        } else if reason != "free" {
            // Another sender can exhaust the address budget without exhausting
            // this user's request budget (which would legitimately return 429).
            let (other, _) = signup(auth, db, &email("budget-sender")).await;
            let (count, hours_ago) = if reason == "hourly_budget" {
                (3, 0_i32)
            } else {
                (5, 2)
            };
            for _ in 0..count {
                sqlx::query("INSERT INTO public.notification_outbox(kind,user_id,recipient_limit_hmac,state,sent_at,created_at) VALUES('email_change.taken',$1,$2,'sent',now(),now()-$3*interval '1 hour')")
                    .bind(other.user.id).bind(keys().limit_mac(target.limit()).as_slice()).bind(hours_ago).execute(db).await.expect("address budget fixture");
            }
        }
        auth.request_email_change(&current.digest, &target, keys().limit_mac(target.limit()))
            .await
            .expect("accepted suppressed request");
        let outbox = outbox(db, view.user.id).await;
        let state: String =
            sqlx::query_scalar("SELECT state FROM public.notification_outbox WHERE id=$1")
                .bind(outbox)
                .fetch_one(db)
                .await
                .expect("suppressed state");
        assert_eq!(
            state,
            if reason == "free" {
                "pending"
            } else {
                "cancelled"
            },
            "{reason}"
        );
        assert_pending(auth, &current, true).await;
        if matches!(reason, "free" | "taken") {
            assert_eq!(sender().poll().await.expect("taken notice"), MailPoll::Sent);
            assert_pending(auth, &current, true).await;
        }
        let tokens: i64 =
            sqlx::query_scalar("SELECT count(*) FROM public.one_time_token WHERE outbox_id=$1")
                .bind(outbox)
                .fetch_one(db)
                .await
                .expect("suppressed tokens");
        assert_eq!(tokens, if reason == "free" { 1 } else { 0 });
        sqlx::query("UPDATE public.notification_outbox SET created_at=now()-interval '59 minutes' WHERE id=$1")
            .bind(outbox).execute(db).await.expect("59 minutes after acceptance");
        assert_pending(auth, &current, true).await;
        age_request(db, outbox).await;
        // A still-live token, including one minted by the previous worker,
        // must not extend the observable window beyond the request's hour.
        assert_pending(auth, &current, false).await;
        cancel(auth, &current).await;
    }
}

async fn all_outbox_states(auth: &PgAuth, db: &PgPool) {
    for state in [
        "pending",
        "deferred",
        "sending",
        "sent",
        "failed",
        "cancelled",
    ] {
        let address = email("outbox-states");
        let (view, current) = signup(auth, db, &address).await;
        stepup(auth, &current, &address).await;
        let target = email("outbox-states-target");
        auth.request_email_change(&current.digest, &target, keys().limit_mac(target.limit()))
            .await
            .expect("request");
        let outbox = outbox(db, view.user.id).await;
        sqlx::query("UPDATE public.notification_outbox SET state=$2 WHERE id=$1")
            .bind(outbox)
            .bind(state)
            .execute(db)
            .await
            .expect("outbox state fixture");
        assert_pending(auth, &current, true).await;
        age_request(db, outbox).await;
        assert_pending(auth, &current, false).await;
        cancel(auth, &current).await;
    }
}

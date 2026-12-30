//! Request deadlines at the private claim/pre-SMTP transaction boundaries.
use super::{Candidate, pre_smtp};
use crate::mail::{MailConfig, MailPoll, PgMail};
use metrilark_core::config::PostgresSettings;
use metrilark_identity::SessionKeys;
use std::sync::Arc;
use uuid::Uuid;

async fn fixture(label: &str) -> (PgMail, sqlx::PgPool, Uuid) {
    let port = std::env::var("METRILARK_AUTH_TEST_PG_PORT")
        .expect("dedicated PG port")
        .parse()
        .expect("PG port");
    let database = std::env::var("METRILARK_AUTH_TEST_PG_DATABASE").unwrap_or("metrilark".into());
    let config = PostgresSettings {
        host: "127.0.0.1".into(),
        port,
        user: "cp_api".into(),
        database: database.clone(),
        max_connections: 4,
        acquire_timeout_ms: 5000,
        password: Some("fixture-only-unused-trust-password".into()),
        password_file: None,
    };
    let db = sqlx::PgPool::connect(&format!("postgres://postgres@127.0.0.1:{port}/{database}"))
        .await
        .expect("owned fixture");
    let email = format!("storage104-{label}@example.test");
    let user = sqlx::query_scalar(
        "INSERT INTO public.user(email,email_canonical) VALUES($1,$1) RETURNING id",
    )
    .bind(email)
    .fetch_one(&db)
    .await
    .expect("fixture user");
    let keys = Arc::new(
        SessionKeys::new(
            1,
            "fixture-master-key-00000000000000000000".into(),
            None,
            "fixture-suppression-key-000000000000000".into(),
        )
        .expect("fixture keys"),
    );
    let sender = PgMail::new(
        &config,
        MailConfig {
            host: "127.0.0.1".into(),
            port: 1,
            from: "robot@example.test".into(),
            origin: "https://dashboard.example.test".into(),
            starttls: false,
            env: None,
            credentials: None,
            google: false,
        },
        keys,
    )
    .expect("worker");
    (sender, db, user)
}

async fn queued(
    db: &sqlx::PgPool,
    user: Uuid,
    state: &str,
    minutes: i32,
    attempts: i16,
) -> Candidate {
    let id = sqlx::query_scalar("INSERT INTO public.notification_outbox(kind,user_id,email_change_seq,recipient,recipient_limit_hmac,state,created_at,attempts) VALUES('email_change.confirm',$1,0,'target@example.test',$2,$3,now()-$4*interval '1 minute',$5) RETURNING id")
        .bind(user).bind([0_u8; 32].as_slice()).bind(state).bind(minutes).bind(attempts)
        .fetch_one(db).await.expect("fixture outbox");
    Candidate {
        id,
        user_id: Some(user),
        request_id: None,
        invitation_id: None,
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn email_change_tokens_and_retry_share_deadline_and_expire_before_smtp() {
    let (sender, db, user) = fixture("mail-deadline-retry").await;
    let candidate = queued(&db, user, "pending", 5, 0).await;
    let mut last_claim = None;
    for attempt in 1..=2 {
        let mut tx = sender.pool.begin().await.expect("claim transaction");
        let claim = sender
            .claim(&mut tx, &candidate)
            .await
            .expect("claim")
            .expect("live request");
        tx.commit().await.expect("claim commit");
        let (count, capped): (i64, bool) = sqlx::query_as("SELECT count(*),bool_and(t.expires_at=n.created_at+interval '1 hour') FROM public.one_time_token t JOIN public.notification_outbox n ON n.id=t.outbox_id WHERE n.id=$1")
            .bind(candidate.id).fetch_one(&db).await.expect("deadline");
        assert_eq!(count, attempt);
        assert!(
            capped,
            "each retry must retain the accepted request's deadline"
        );
        last_claim = Some(claim);
        if attempt == 1 {
            sqlx::query("UPDATE public.notification_outbox SET state='pending' WHERE id=$1")
                .bind(candidate.id)
                .execute(&db)
                .await
                .expect("simulate retry after crash");
        }
    }
    // Exercise the second guard independently of the token lookup: even a
    // legacy token still alive must not permit SMTP after the request window.
    sqlx::query(
        "UPDATE public.notification_outbox SET created_at=now()-interval '61 minutes' WHERE id=$1",
    )
    .bind(candidate.id)
    .execute(&db)
    .await
    .expect("deadline passed after claim");
    let live: bool = sqlx::query_scalar(
        "SELECT bool_and(expires_at>now()) FROM public.one_time_token WHERE outbox_id=$1",
    )
    .bind(candidate.id)
    .fetch_one(&db)
    .await
    .expect("token still live");
    assert!(live);
    let mut tx = sender.pool.begin().await.expect("pre-SMTP transaction");
    assert!(
        !pre_smtp(&mut tx, &candidate, &last_claim.expect("claim"))
            .await
            .expect("pre-SMTP")
    );
    tx.commit().await.expect("pre-SMTP commit");
    let state: String =
        sqlx::query_scalar("SELECT state FROM public.notification_outbox WHERE id=$1")
            .bind(candidate.id)
            .fetch_one(&db)
            .await
            .expect("cancelled row");
    assert_eq!(state, "cancelled");
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn expired_email_change_initial_and_retry_claims_never_mint_or_dial_smtp() {
    let (sender, db, user) = fixture("mail-deadline-expired").await;
    for (state, attempts) in [("pending", 0), ("sending", 1)] {
        let candidate = queued(&db, user, state, 61, attempts).await;
        // Port 1 is unused: a connection attempt would produce an SMTP alert.
        assert_eq!(sender.poll().await.expect("poll"), MailPoll::Idle);
        let (state, attempts_after): (String, i16) =
            sqlx::query_as("SELECT state,attempts FROM public.notification_outbox WHERE id=$1")
                .bind(candidate.id)
                .fetch_one(&db)
                .await
                .expect("outbox");
        assert_eq!(state, "cancelled");
        assert_eq!(attempts_after, attempts);
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM public.one_time_token WHERE outbox_id=$1")
                .bind(candidate.id)
                .fetch_one(&db)
                .await
                .expect("no token");
        assert_eq!(count, 0);
    }
}

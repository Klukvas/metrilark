//! Real LOGIN-role tests against an explicitly supplied disposable task database.
#![cfg(feature = "test-hooks")]
use chrono::{DateTime, Duration, Utc};
use metrilark_core::config::PostgresSettings;
use metrilark_identity::{
    EmailForms, RawToken, SecretString, SessionKeys, StoredPassword, TokenDigest,
};
use metrilark_storage::{
    auth::{AuthError, NewSession, PgAuth, SessionView, TokenKind},
    janitor::PgJanitor,
    mail::{MailConfig, MailPoll, PgMail},
    operator::PgOperator,
};
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;
mod auth_confirm_cases;
mod auth_delayed_failure_cases;
mod auth_email_pending_cases;
mod auth_login_cases;
mod auth_mail_cases;
mod auth_race_cases;
mod auth_retention_cases;

fn settings(role: &str) -> PostgresSettings {
    PostgresSettings {
        host: "127.0.0.1".into(),
        port: std::env::var("METRILARK_AUTH_TEST_PG_PORT")
            .expect("dedicated PG port")
            .parse()
            .expect("port"),
        user: role.into(),
        database: std::env::var("METRILARK_AUTH_TEST_PG_DATABASE").unwrap_or("metrilark".into()),
        max_connections: 4,
        acquire_timeout_ms: 5000,
        password: Some("fixture-only-unused-trust-password".into()),
        password_file: None,
    }
}
fn random_id() -> Uuid {
    let token = RawToken::generate().expect("random");
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&token.digest().as_bytes()[..16]);
    Uuid::from_bytes(bytes)
}
fn email(label: &str) -> EmailForms {
    EmailForms::parse(&format!(
        "storage104-{label}-{}@example.test",
        random_id().simple()
    ))
    .expect("email")
}
fn new_session() -> NewSession {
    NewSession {
        digest: RawToken::generate().expect("token").session_digest(),
        device_label: "Firefox · Linux".into(),
    }
}
fn password() -> StoredPassword {
    StoredPassword {
        phc: SecretString::from("fixture-only-phc-never-an-actual-credential"),
        pepper_kid: 1,
    }
}
fn keys() -> Arc<SessionKeys> {
    Arc::new(
        SessionKeys::new(
            1,
            SecretString::from("fixture-master-key-00000000000000000000"),
            None,
            SecretString::from("fixture-suppression-key-000000000000000"),
        )
        .expect("keys"),
    )
}
async fn owner() -> PgPool {
    let config = settings("postgres");
    PgPool::connect(&format!(
        "postgres://postgres@127.0.0.1:{}/{}",
        config.port, config.database
    ))
    .await
    .expect("owner fixture pool")
}
async fn signup(auth: &PgAuth, db: &PgPool, address: &EmailForms) -> (SessionView, NewSession) {
    auth.registration(address, keys().limit_mac(address.limit()))
        .await
        .expect("register");
    let request:Uuid=sqlx::query_scalar("SELECT id FROM public.registration_request WHERE email_canonical=$1 ORDER BY created_at DESC LIMIT 1").bind(address.canonical()).fetch_one(db).await.expect("request");
    let token = RawToken::generate().expect("token");
    sqlx::query("INSERT INTO public.one_time_token(kind,registration_request_id,token_hash,expires_at) VALUES('registration',$1,$2,now()+interval '1 hour')").bind(request).bind(token.digest().as_bytes().as_slice()).execute(db).await.expect("hashed fixture token");
    assert!(
        auth.preflight(&token.digest(), TokenKind::Registration)
            .await
            .expect("preflight")
            .is_some()
    );
    let new = new_session();
    let view = auth
        .confirm_registration(&token.digest(), &password(), None, &new)
        .await
        .expect("confirmation");
    assert!(matches!(
        auth.confirm_registration(&token.digest(), &password(), None, &new_session())
            .await,
        Err(AuthError::TokenInvalid)
    ));
    let scrub: (Option<String>, Option<String>) =
        sqlx::query_as("SELECT email,email_canonical FROM public.registration_request WHERE id=$1")
            .bind(request)
            .fetch_one(db)
            .await
            .expect("scrub");
    assert_eq!(scrub, (None, None));
    (view, new)
}
async fn stepup(auth: &PgAuth, session: &NewSession, address: &EmailForms) {
    let candidate = auth
        .password_candidate(address)
        .await
        .expect("candidate")
        .expect("password");
    assert!(
        auth.reauthenticate(
            &session.digest,
            &candidate,
            true,
            None,
            keys().limit_mac(address.limit())
        )
        .await
        .expect("reauth")
    );
}
async fn lifecycle(auth: &PgAuth, db: &PgPool) {
    let address = email("lifecycle");
    let (view, first) = signup(auth, db, &address).await;
    assert!(view.reauthenticated_until.is_none());
    assert!(matches!(
        auth.change_password(
            &first.digest,
            &password(),
            &new_session(),
            [0; 32],
            metrilark_storage::auth::GoogleLink::Remove
        )
        .await,
        Err(AuthError::ReauthenticationRequired)
    ));
    let candidate = auth
        .password_candidate(&address)
        .await
        .expect("candidate")
        .expect("password");
    let second = new_session();
    let login = auth
        .finish_login(&candidate, true, None, &second, None, [0; 32])
        .await
        .expect("login")
        .expect("valid");
    assert!(login.reauthenticated_until.is_none());
    assert_eq!(auth.sessions(&first.digest).await.expect("list").len(), 2);
    stepup(auth, &first, &address).await;
    let replacement = new_session();
    auth.change_password(
        &first.digest,
        &password(),
        &replacement,
        [0; 32],
        metrilark_storage::auth::GoogleLink::Remove,
    )
    .await
    .expect("change");
    assert!(
        auth.session(&first.digest, false)
            .await
            .expect("session")
            .is_none()
    );
    assert!(
        auth.session(&second.digest, false)
            .await
            .expect("session")
            .is_none()
    );
    assert!(
        auth.finish_login(&candidate, true, None, &new_session(), None, [0; 32])
            .await
            .expect("stale")
            .is_none()
    );
    assert!(
        auth.session(&replacement.digest, false)
            .await
            .expect("current")
            .expect("current")
            .reauthenticated_until
            .is_none()
    );
    assert!(matches!(
        auth.revoke_session(&replacement.digest, random_id()).await,
        Err(AuthError::NotFound)
    ));
    auth.update_name(&replacement.digest, Some("Account holder"))
        .await
        .expect("name");
    assert!(
        !auth
            .security_events(&replacement.digest, None, 100)
            .await
            .expect("events")
            .is_empty()
    );
    auth.revoke_others(&replacement.digest)
        .await
        .expect("others");
    auth.logout(&replacement.digest).await.expect("logout");
    assert!(
        auth.session(&replacement.digest, false)
            .await
            .expect("logout")
            .is_none()
    );
}
async fn failures_and_hold(auth: &PgAuth, db: &PgPool) {
    let address = email("failed");
    let (view, session) = signup(auth, db, &address).await;
    for _ in 0..100 {
        let candidate = auth
            .password_candidate(&address)
            .await
            .expect("candidate")
            .expect("enabled");
        assert!(
            auth.finish_login(&candidate, false, None, &new_session(), None, [0; 32])
                .await
                .expect("failure")
                .is_none()
        );
    }
    assert!(
        auth.password_candidate(&address)
            .await
            .expect("disabled")
            .is_none()
    );
    // Failures aggregate per UTC hour: a run across an hour boundary leaves
    // two rows, whose counts together are every failure.
    let (count, hours): (i64, i64) = sqlx::query_as(
        "SELECT coalesce(sum(count),0)::bigint, count(*) FROM public.account_event WHERE user_id=$1 AND action='login.failed'",
    )
    .bind(view.user.id)
    .fetch_one(db)
    .await
    .expect("hour aggregates");
    assert_eq!(count, 100);
    assert!((1..=2).contains(&hours), "{hours} hour rows");
    let notices:i64=sqlx::query_scalar("SELECT count(*) FROM public.notification_outbox WHERE user_id=$1 AND kind='password.disabled'").bind(view.user.id).fetch_one(db).await.expect("one notice");
    assert_eq!(notices, 1);
    assert!(
        auth.session(&session.digest, false)
            .await
            .expect("disabled session remains")
            .is_some()
    );
    sqlx::query("INSERT INTO public.registry_hold(registry_seq,kind,user_id) VALUES($2,'user',$1)")
        .bind(view.user.id)
        .bind(
            (u64::from_be_bytes(*random_id().as_bytes().first_chunk::<8>().expect("bytes"))
                & (i64::MAX as u64)) as i64,
        )
        .execute(db)
        .await
        .expect("hold");
    assert!(
        auth.session(&session.digest, false)
            .await
            .expect("held")
            .is_none()
    );
    auth.registration(&address, [4; 32])
        .await
        .expect("held neutral registration");
    auth.recovery(&address, [4; 32])
        .await
        .expect("held neutral recovery");
    assert!(
        auth.password_candidate(&address)
            .await
            .expect("held candidate")
            .is_none()
    );
}
async fn token_race(auth: &PgAuth, db: &PgPool) {
    let address = email("recovery");
    let (view, old) = signup(auth, db, &address).await;
    let token = RawToken::generate().expect("token");
    sqlx::query("INSERT INTO public.one_time_token(kind,user_id,token_hash,expires_at) VALUES('recovery',$1,$2,now()+interval '30 minutes')").bind(view.user.id).bind(token.digest().as_bytes().as_slice()).execute(db).await.expect("token hash");
    let digest = token.digest();
    let a = new_session();
    let b = new_session();
    let hash = password();
    let (a_result, b_result) = tokio::join!(
        auth.confirm_recovery(&digest, &hash, &a, [0; 32]),
        auth.confirm_recovery(&digest, &hash, &b, [0; 32])
    );
    assert_eq!(
        usize::from(a_result.is_ok()) + usize::from(b_result.is_ok()),
        1
    );
    assert!(
        auth.session(&old.digest, false)
            .await
            .expect("old revoked")
            .is_none()
    );
    assert!(
        auth.preflight(&digest, TokenKind::Recovery)
            .await
            .expect("consumed preflight")
            .is_none()
    );
}
async fn email_conflict(auth: &PgAuth, db: &PgPool) {
    let address = email("change");
    let (view, current) = signup(auth, db, &address).await;
    stepup(auth, &current, &address).await;
    let target = email("taken");
    let (_other, other_session) = signup(auth, db, &target).await;
    // A token can be sent before the target becomes occupied; fixture represents that race.
    sqlx::query("UPDATE public.user SET email_change_seq=1 WHERE id=$1")
        .bind(view.user.id)
        .execute(db)
        .await
        .expect("generation");
    let token = RawToken::generate().expect("token");
    sqlx::query("INSERT INTO public.one_time_token(kind,user_id,token_hash,expires_at,new_email,new_email_canonical,email_change_seq) VALUES('email_change',$1,$2,now()+interval '1 hour',$3,$4,1)").bind(view.user.id).bind(token.digest().as_bytes().as_slice()).bind(target.raw()).bind(target.canonical()).execute(db).await.expect("email token");
    assert!(matches!(
        auth.confirm_email_change(
            &token.digest(),
            Some(&current.digest),
            &new_session(),
            [0; 32]
        )
        .await,
        Err(AuthError::AlreadyExists)
    ));
    let state:(Option<DateTime<Utc>>,Option<String>,Option<String>)=sqlx::query_as("SELECT consumed_at,new_email,new_email_canonical FROM public.one_time_token WHERE token_hash=$1").bind(token.digest().as_bytes().as_slice()).fetch_one(db).await.expect("consumed scrubbed");
    assert!(state.0.is_some());
    assert_eq!((state.1, state.2), (None, None));
    assert!(
        auth.session(&other_session.digest, false)
            .await
            .expect("other unchanged")
            .is_some()
    );
    let next = email("new");
    auth.request_email_change(&current.digest, &next, keys().limit_mac(next.limit()))
        .await
        .expect("request");
    auth.cancel_email_change(&current.digest)
        .await
        .expect("cancel");
    let seq: i64 = sqlx::query_scalar("SELECT email_change_seq FROM public.user WHERE id=$1")
        .bind(view.user.id)
        .fetch_one(db)
        .await
        .expect("generation");
    assert_eq!(seq, 4);
}
async fn budgets(auth: &PgAuth, db: &PgPool) {
    let address = email("budget");
    let mac = keys().limit_mac(address.limit());
    let mut requests = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let auth = auth.clone();
        let address = address.clone();
        requests.spawn(async move { auth.registration(&address, mac).await });
    }
    while let Some(result) = requests.join_next().await {
        result.expect("concurrent request").expect("neutral")
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.notification_outbox WHERE recipient_limit_hmac=$1",
    )
    .bind(mac.as_slice())
    .fetch_one(db)
    .await
    .expect("budget");
    assert_eq!(count, 3);
    let (view, current) = signup(auth, db, &email("userbudget")).await;
    let candidate = auth
        .password_candidate(&view.user.email)
        .await
        .expect("candidate")
        .expect("enabled");
    auth.reauthenticate(&current.digest, &candidate, true, None, [0; 32])
        .await
        .expect("stepup");
    let target = email("targetbudget");
    for _ in 0..3 {
        auth.request_email_change(&current.digest, &target, [7; 32])
            .await
            .expect("accepted")
    }
    assert!(matches!(
        auth.request_email_change(&current.digest, &target, [7; 32])
            .await,
        Err(AuthError::UserRateLimited { .. })
    ));
}
async fn retention(db: &PgPool) {
    let janitor = PgJanitor::new(&settings("cp_janitor")).expect("janitor");
    let request:Uuid=sqlx::query_scalar("INSERT INTO public.registration_request(email,email_canonical,expires_at) VALUES('storage104-expired@example.test','storage104-expired@example.test',now()-interval '1 second') RETURNING id").fetch_one(db).await.expect("expired request");
    let mut ids = Vec::new();
    for state in ["pending", "deferred", "sending"] {
        let id:Uuid=sqlx::query_scalar("INSERT INTO public.notification_outbox(kind,registration_request_id,recipient,recipient_limit_hmac,state) VALUES('registration',$1,'storage104-expired@example.test',$2,$3) RETURNING id").bind(request).bind([8u8;32].as_slice()).bind(state).fetch_one(db).await.expect("expiry state");
        ids.push(id);
    }
    janitor.run_now_for_test().await.expect("real expiry");
    let row: (Option<String>, Option<String>) =
        sqlx::query_as("SELECT email,email_canonical FROM public.registration_request WHERE id=$1")
            .bind(request)
            .fetch_one(db)
            .await
            .expect("scrubbed");
    assert_eq!(row, (None, None));
    for id in &ids {
        let (state, recipient): (String, Option<String>) =
            sqlx::query_as("SELECT state,recipient FROM public.notification_outbox WHERE id=$1")
                .bind(id)
                .fetch_one(db)
                .await
                .expect("cancelled");
        assert_eq!(state, "cancelled");
        assert!(recipient.is_none());
        let late=sqlx::query("UPDATE public.notification_outbox SET state='sent',sent_at=now() WHERE id=$1 AND state='sending' AND attempts=0").bind(id).execute(db).await.expect("late CAS");
        assert_eq!(late.rows_affected(), 0);
    }
    let terminal: DateTime<Utc> =
        sqlx::query_scalar("SELECT terminal_at FROM public.notification_outbox WHERE id=$1")
            .bind(ids[0])
            .fetch_one(db)
            .await
            .expect("server terminal");
    janitor
        .run_at_for_test(terminal + Duration::hours(48) - Duration::seconds(1))
        .await
        .expect("47:59:59");
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.notification_outbox WHERE id=$1)")
            .bind(ids[0])
            .fetch_one(db)
            .await
            .expect("retained");
    assert!(exists);
    sqlx::query("INSERT INTO public.maintenance_pause(job,reason) VALUES('retention','fixture')")
        .execute(db)
        .await
        .expect("pause");
    assert!(
        janitor
            .run_at_for_test(terminal + Duration::hours(48))
            .await
            .expect("paused")
            .paused
    );
    sqlx::query("DELETE FROM public.maintenance_pause WHERE job='retention'")
        .execute(db)
        .await
        .expect("resume");
    janitor
        .run_at_for_test(terminal + Duration::hours(48))
        .await
        .expect("48h");
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.notification_outbox WHERE id=$1)")
            .bind(ids[0])
            .fetch_one(db)
            .await
            .expect("deleted");
    assert!(!exists);
}
async fn operator(auth: &PgAuth, db: &PgPool) {
    let (a, a_session) = signup(auth, db, &email("operatora")).await;
    let (b, b_session) = signup(auth, db, &email("operatorb")).await;
    let operator = PgOperator::new(&settings("cp_operator_cli")).expect("operator");
    for user in [a.user.id, b.user.id] {
        sqlx::query("INSERT INTO public.user_identity(user_id,provider,subject) VALUES($1,'google',$1::text)")
            .bind(user)
            .execute(db)
            .await
            .expect("google link");
    }
    operator.revoke_user(a.user.id).await.expect("revoke A");
    assert_eq!(linked(db, [a.user.id, b.user.id]).await, [b.user.id]);
    assert!(
        auth.session(&a_session.digest, false)
            .await
            .expect("A revoked")
            .is_none()
    );
    assert!(
        auth.session(&b_session.digest, false)
            .await
            .expect("B live")
            .is_some()
    );
    let versions: Vec<(Uuid, i64)> =
        sqlx::query_as("SELECT id,authz_version FROM public.user WHERE id IN ($1,$2) ORDER BY id")
            .bind(a.user.id)
            .bind(b.user.id)
            .fetch_all(db)
            .await
            .expect("versions");
    assert_eq!(versions.iter().find(|r| r.0 == a.user.id).expect("A").1, 1);
    assert_eq!(versions.iter().find(|r| r.0 == b.user.id).expect("B").1, 0);
    sqlx::query("REVOKE INSERT(id,at,actor_kind,actor_user_id,target_type,target_id,details,action) ON public.operator_event FROM cp_operator_cli")
        .execute(db)
        .await
        .expect("inject audit failure");
    let failed = operator.revoke_user(b.user.id).await;
    sqlx::query("GRANT INSERT(id,at,actor_kind,actor_user_id,target_type,target_id,details,action) ON public.operator_event TO cp_operator_cli").execute(db).await.expect("restore exact grants");
    assert!(failed.is_err());
    assert!(
        auth.session(&b_session.digest, false)
            .await
            .expect("rollback B")
            .is_some()
    );
    let version: i64 = sqlx::query_scalar("SELECT authz_version FROM public.user WHERE id=$1")
        .bind(b.user.id)
        .fetch_one(db)
        .await
        .expect("rollback version");
    assert_eq!(version, 0);
    assert_eq!(linked(db, [a.user.id, b.user.id]).await, [b.user.id]);
}
/// Which of these users still have a Google link.
async fn linked(db: &PgPool, users: [Uuid; 2]) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT user_id FROM public.user_identity WHERE user_id=ANY($1)")
        .bind(users.as_slice())
        .fetch_all(db)
        .await
        .expect("links")
}
async fn mail(auth: &PgAuth, db: &PgPool) {
    // Only fixtures created by this module are terminalized, preserving unrelated data.
    sqlx::query("UPDATE public.notification_outbox SET state='cancelled' WHERE state IN('pending','deferred','sending') AND (user_id IN(SELECT id FROM public.user WHERE email LIKE 'storage104-%@example.test') OR registration_request_id IN(SELECT id FROM public.registration_request WHERE email LIKE 'storage104-%@example.test'))").execute(db).await.expect("own pending fixtures");
    let address = email("mailpit");
    auth.registration(&address, keys().limit_mac(address.limit()))
        .await
        .expect("register mail");
    let sender = PgMail::new(
        &settings("cp_api"),
        MailConfig {
            host: "127.0.0.1".into(),
            port: std::env::var("METRILARK_AUTH_TEST_SMTP_PORT")
                .expect("Mailpit port")
                .parse()
                .expect("port"),
            from: "robot@example.test".into(),
            origin: "https://dashboard.example.test".into(),
            starttls: false,
            env: None,
            credentials: None,
            google: false,
        },
        keys(),
    )
    .expect("sender");
    assert_eq!(sender.poll().await.expect("SMTP"), MailPoll::Sent);
    let sent:i64=sqlx::query_scalar("SELECT count(*) FROM public.notification_outbox WHERE recipient_limit_hmac=$1 AND state='sent' AND recipient IS NULL AND terminal_at IS NOT NULL").bind(keys().limit_mac(address.limit()).as_slice()).fetch_one(db).await.expect("terminal");
    assert_eq!(sent, 1);
    let token_count:i64=sqlx::query_scalar("SELECT count(*) FROM public.one_time_token WHERE registration_request_id IN(SELECT id FROM public.registration_request WHERE email_canonical=$1) AND expires_at<=(SELECT expires_at FROM public.registration_request WHERE email_canonical=$1 ORDER BY created_at DESC LIMIT 1)").bind(address.canonical()).fetch_one(db).await.expect("token expiry cap");
    assert_eq!(token_count, 1);
}
#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles and local Mailpit"]
async fn auth_persistence_real_roles_and_smtp() {
    let db = owner().await;
    let auth = PgAuth::new(&settings("cp_api")).expect("auth");
    auth_email_pending_cases::lifecycle(&auth, &db).await;
    lifecycle(&auth, &db).await;
    failures_and_hold(&auth, &db).await;
    token_race(&auth, &db).await;
    email_conflict(&auth, &db).await;
    budgets(&auth, &db).await;
    auth_mail_cases::recovery_budget(&auth, &db).await;
    retention(&db).await;
    auth_retention_cases::terminal_variants(&db).await;
    auth_retention_cases::nightly_retry(&db).await;
    operator(&auth, &db).await;
    mail(&auth, &db).await;
    auth_mail_cases::suppression(&auth, &db).await;
    auth_mail_cases::held_recipient(&auth, &db).await;
    auth_confirm_cases::taken_address_conflict(&auth, &db).await;
    auth_confirm_cases::unique_index_race(&auth, &db).await;
    auth_confirm_cases::failed_confirmation_leaves_no_trace(&auth, &db).await;
    auth_race_cases::expiry_before_claim(&auth, &db).await;
    auth_race_cases::expiry_during_smtp(&auth, &db).await;
    auth_race_cases::crashed_sending_is_retried(&auth, &db).await;
    auth_race_cases::email_change_during_smtp(&auth, &db).await;
    auth_race_cases::sender_rejection_keeps_the_letter(&auth, &db).await;
    auth_race_cases::unreadable_row_does_not_block_the_queue(&auth, &db).await;
    db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles"]
async fn login_rotates_only_the_presented_live_session_atomically() {
    let db = owner().await;
    let auth = PgAuth::new(&settings("cp_api")).expect("auth");
    auth_login_cases::rotation(&auth, &db).await;
    db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles; orders success transaction start before miss"]
async fn concurrent_success_started_before_miss_can_leave_streak_one() {
    let db = owner().await;
    let auth = PgAuth::new(&settings("cp_api")).expect("auth");
    auth_delayed_failure_cases::concurrent_success_can_leave_one_failure(&auth, &db).await;
    db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles; success completes before delayed miss write"]
async fn delayed_failure_after_completed_login_or_stepup_keeps_streak_zero() {
    let db = owner().await;
    let auth = PgAuth::new(&settings("cp_api")).expect("auth");
    auth_delayed_failure_cases::completed_success_preserves_reset(&auth, &db).await;
    db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles; miss commits before successful reset"]
async fn recorded_failure_before_login_or_stepup_is_reset_to_zero() {
    let db = owner().await;
    let auth = PgAuth::new(&settings("cp_api")).expect("auth");
    auth_delayed_failure_cases::success_after_recorded_failure_resets(&auth, &db).await;
    db.close().await;
}

#[tokio::test]
#[ignore = "requires dedicated task PG LOGIN roles; login and step-up both disable at 100"]
async fn failures_without_success_count_and_disable_at_one_hundred() {
    let db = owner().await;
    let auth = PgAuth::new(&settings("cp_api")).expect("auth");
    auth_delayed_failure_cases::failures_without_success_reach_threshold(&auth, &db).await;
    db.close().await;
}

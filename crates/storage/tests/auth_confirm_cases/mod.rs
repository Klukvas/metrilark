//! Registration confirmation on an address that became an account (409, contract 0-40)
//! and all-or-nothing behaviour when a statement inside the transaction fails.
use super::*;

/// A registration request and a live token for `address`, as the worker would leave them.
async fn pending_confirmation(db: &PgPool, address: &EmailForms) -> (Uuid, TokenDigest) {
    let request: Uuid = sqlx::query_scalar("INSERT INTO public.registration_request(email,email_canonical,expires_at) VALUES($1,$2,now()+interval '1 day') RETURNING id").bind(address.raw()).bind(address.canonical()).fetch_one(db).await.expect("request");
    let token = RawToken::generate().expect("token");
    sqlx::query("INSERT INTO public.one_time_token(kind,registration_request_id,token_hash,expires_at) VALUES('registration',$1,$2,now()+interval '1 hour')").bind(request).bind(token.digest().as_bytes().as_slice()).execute(db).await.expect("token");
    (request, token.digest())
}

async fn consumed(db: &PgPool, digest: &TokenDigest) -> bool {
    sqlx::query_scalar::<_, Option<DateTime<Utc>>>(
        "SELECT consumed_at FROM public.one_time_token WHERE token_hash=$1",
    )
    .bind(digest.as_bytes().as_slice())
    .fetch_one(db)
    .await
    .expect("token row")
    .is_some()
}

async fn count(db: &PgPool, sql: &'static str, id: Uuid) -> i64 {
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_one(db)
        .await
        .expect("count")
}

/// The address became an account between the letter and the click: 409, the token
/// is spent for good, nothing is created and the existing owner hears nothing.
pub(super) async fn taken_address_conflict(auth: &PgAuth, db: &PgPool) {
    let address = email("confirm-taken");
    let (owner, _) = signup(auth, db, &address).await;
    let sessions_sql = "SELECT count(*) FROM public.auth_session WHERE user_id=$1";
    let mail_sql = "SELECT count(*) FROM public.notification_outbox WHERE user_id=$1";
    let (sessions, mail) = (
        count(db, sessions_sql, owner.user.id).await,
        count(db, mail_sql, owner.user.id).await,
    );
    let (request, digest) = pending_confirmation(db, &address).await;
    let result = auth
        .confirm_registration(&digest, &password(), None, &new_session())
        .await;
    assert!(matches!(result, Err(AuthError::AlreadyExists)));
    assert!(consumed(db, &digest).await, "409 still spends the token");
    let users: i64 =
        sqlx::query_scalar("SELECT count(*) FROM public.user WHERE email_canonical=$1")
            .bind(address.canonical())
            .fetch_one(db)
            .await
            .expect("users");
    assert_eq!(users, 1);
    assert_eq!(count(db, sessions_sql, owner.user.id).await, sessions);
    assert_eq!(
        count(db, mail_sql, owner.user.id).await,
        mail,
        "no letter to the owner"
    );
    let scrubbed: Option<String> =
        sqlx::query_scalar("SELECT email FROM public.registration_request WHERE id=$1")
            .bind(request)
            .fetch_one(db)
            .await
            .expect("request");
    assert!(scrubbed.is_none());
}

/// Two confirmations for the same new address race on the unique index:
/// exactly one account is created and the loser gets the same 409.
pub(super) async fn unique_index_race(auth: &PgAuth, db: &PgPool) {
    let address = email("confirm-race");
    let (_, first) = pending_confirmation(db, &address).await;
    let (_, second) = pending_confirmation(db, &address).await;
    let (stored, first_session, second_session) = (password(), new_session(), new_session());
    let (a, b) = tokio::join!(
        auth.confirm_registration(&first, &stored, None, &first_session),
        auth.confirm_registration(&second, &stored, None, &second_session),
    );
    let conflicts = [&a, &b]
        .iter()
        .filter(|r| matches!(r, Err(AuthError::AlreadyExists)))
        .count();
    assert_eq!((a.is_ok() as usize + b.is_ok() as usize, conflicts), (1, 1));
    assert!(consumed(db, &first).await && consumed(db, &second).await);
}

/// A statement failing late in the transaction rolls everything back: the token
/// stays live, no user exists and the request keeps its address.
pub(super) async fn failed_confirmation_leaves_no_trace(auth: &PgAuth, db: &PgPool) {
    let address = email("confirm-atomic");
    let (request, digest) = pending_confirmation(db, &address).await;
    // The login event is written after the user, password and scrub: make it fail.
    sqlx::query("REVOKE INSERT(action,at,count,details,first_at,hour_utc,id,last_at,user_id) ON public.account_event FROM cp_api").execute(db).await.expect("inject failure");
    let result = auth
        .confirm_registration(&digest, &password(), None, &new_session())
        .await;
    sqlx::query("GRANT INSERT(action,at,count,details,first_at,hour_utc,id,last_at,user_id) ON public.account_event TO cp_api").execute(db).await.expect("restore exact grants");
    assert!(matches!(result, Err(AuthError::Unavailable)));
    assert!(!consumed(db, &digest).await, "token survives the rollback");
    let users: i64 =
        sqlx::query_scalar("SELECT count(*) FROM public.user WHERE email_canonical=$1")
            .bind(address.canonical())
            .fetch_one(db)
            .await
            .expect("users");
    assert_eq!(users, 0);
    let kept: Option<String> =
        sqlx::query_scalar("SELECT email FROM public.registration_request WHERE id=$1")
            .bind(request)
            .fetch_one(db)
            .await
            .expect("request");
    assert_eq!(kept.as_deref(), Some(address.raw()));
    let session = auth
        .confirm_registration(&digest, &password(), None, &new_session())
        .await;
    assert!(
        session.is_ok(),
        "the same token works once the database recovers"
    );
}

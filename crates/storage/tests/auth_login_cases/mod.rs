//! Login rotation revokes only a valid, presented session of this account.
use super::*;

pub(super) async fn rotation(auth: &PgAuth, db: &PgPool) {
    let address = email("login-rotation");
    let (_, old) = signup(auth, db, &address).await;
    let (_, foreign) = signup(auth, db, &email("login-foreign")).await;
    let candidate = auth
        .password_candidate(&address)
        .await
        .expect("fixture operation")
        .expect("fixture operation");
    let other = new_session();
    auth.finish_login(&candidate, true, None, &other, None, [0; 32])
        .await
        .expect("fixture operation")
        .expect("fixture operation");
    assert!(
        auth.session(&old.digest, false)
            .await
            .expect("fixture operation")
            .is_some()
    );

    // Failed credentials never rotate the valid presented cookie.
    assert!(
        auth.finish_login(
            &candidate,
            false,
            None,
            &new_session(),
            Some(&old.digest),
            [0; 32]
        )
        .await
        .expect("fixture operation")
        .is_none()
    );
    assert!(
        auth.session(&old.digest, false)
            .await
            .expect("fixture operation")
            .is_some()
    );

    // A failed INSERT rolls back the revocation in the same transaction.
    assert!(
        auth.finish_login(&candidate, true, None, &other, Some(&old.digest), [0; 32])
            .await
            .is_err()
    );
    assert!(
        auth.session(&old.digest, false)
            .await
            .expect("fixture operation")
            .is_some()
    );

    let rotated = new_session();
    auth.finish_login(&candidate, true, None, &rotated, Some(&old.digest), [0; 32])
        .await
        .expect("fixture operation")
        .expect("fixture operation");
    assert!(
        auth.session(&old.digest, false)
            .await
            .expect("fixture operation")
            .is_none()
    );
    assert!(
        auth.session(&rotated.digest, false)
            .await
            .expect("fixture operation")
            .is_some()
    );
    assert!(
        auth.session(&other.digest, false)
            .await
            .expect("fixture operation")
            .is_some()
    );
    let revoked: (chrono::DateTime<Utc>, String) =
        sqlx::query_as("SELECT revoked_at,revoke_reason FROM public.auth_session WHERE id_hash=$1")
            .bind(old.digest.as_bytes().as_slice())
            .fetch_one(db)
            .await
            .expect("fixture operation");
    assert_eq!(revoked.1, "login");

    for presented in [&foreign.digest, &old.digest] {
        let new = new_session();
        auth.finish_login(&candidate, true, None, &new, Some(presented), [0; 32])
            .await
            .expect("fixture operation")
            .expect("fixture operation");
        assert!(
            auth.session(&new.digest, false)
                .await
                .expect("fixture operation")
                .is_some()
        );
    }
    assert!(
        auth.session(&foreign.digest, false)
            .await
            .expect("fixture operation")
            .is_some()
    );
    let unchanged: (chrono::DateTime<Utc>, String) =
        sqlx::query_as("SELECT revoked_at,revoke_reason FROM public.auth_session WHERE id_hash=$1")
            .bind(old.digest.as_bytes().as_slice())
            .fetch_one(db)
            .await
            .expect("fixture operation");
    assert_eq!(unchanged, revoked);

    // Both idle and absolute expiry are ignored, without marking them revoked.
    for expiry in ["idle", "absolute"] {
        let expired = new_session();
        auth.finish_login(&candidate, true, None, &expired, None, [0; 32])
            .await
            .expect("fixture operation")
            .expect("fixture operation");
        let sql = if expiry == "idle" {
            "UPDATE public.auth_session SET idle_expires_at=now()-interval '1 second' WHERE id_hash=$1"
        } else {
            "UPDATE public.auth_session SET idle_expires_at=now()-interval '1 second',absolute_expires_at=now()-interval '1 second' WHERE id_hash=$1"
        };
        sqlx::query(sql)
            .bind(expired.digest.as_bytes().as_slice())
            .execute(db)
            .await
            .expect("fixture operation");
        let new = new_session();
        auth.finish_login(&candidate, true, None, &new, Some(&expired.digest), [0; 32])
            .await
            .expect("fixture operation")
            .expect("fixture operation");
        assert!(
            auth.session(&new.digest, false)
                .await
                .expect("fixture operation")
                .is_some()
        );
        let unrevoked: bool = sqlx::query_scalar(
            "SELECT revoked_at IS NULL AND revoke_reason IS NULL FROM public.auth_session WHERE id_hash=$1"
        ).bind(expired.digest.as_bytes().as_slice()).fetch_one(db).await.expect("fixture operation");
        assert!(unrevoked);
    }
}

//! What a linked account may do, and what ends the link.
use super::{
    Answer, Browser, OTHER_PASSWORD, PASSWORD, World, count, gmail, mailbox, sql, stranger,
};
use axum::http::StatusCode;
use serde_json::{Value, json};

const LOCK_PASSWORD: &str = r#"UPDATE public.authenticator a SET disabled_at=now() FROM public."user" u WHERE u.id=a.user_id AND u.email_canonical=:'email';"#;

async fn set_password(
    world: &World,
    browser: &mut Browser,
    password: &str,
    keep_google: Option<bool>,
) {
    let mut body = json!({"new_password": password});
    if let Some(keep) = keep_google {
        body["keep_google"] = json!(keep);
    }
    browser
        .post(world, "/api/me/password", body)
        .await
        .expect(StatusCode::NO_CONTENT);
    let session = browser.get(world, "/api/session").await;
    session.expect(StatusCode::OK);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn an_account_made_by_google_steps_up_with_google() {
    let world = World::new().await;
    let email = gmail();
    let account = stranger(&email);
    let mut browser = Browser::sign_in(&world, &account).await;
    let org = browser
        .post(&world, "/api/v1/orgs", json!({"name": "Google fixture"}))
        .await
        .expect(StatusCode::CREATED);
    let path = format!(
        "/api/v1/orgs/{}/read-tokens",
        org.body["id"].as_str().expect("org")
    );
    let body = json!({"name": "assistant"});
    browser
        .post(&world, &path, body.clone())
        .await
        .refused(StatusCode::FORBIDDEN, "reauth_required");
    browser
        .google(&world, "step_up", &stranger(&email))
        .await
        .failed();
    browser
        .post(&world, &path, body.clone())
        .await
        .refused(StatusCode::FORBIDDEN, "reauth_required");
    let answer = browser.google(&world, "step_up", &account).await;
    assert_eq!(answer.expect(StatusCode::OK).outcome(), "reauthenticated");
    browser
        .post(&world, &path, body)
        .await
        .expect(StatusCode::CREATED);
}

/// M2: Google is the weaker proof, so it never stands in for a password.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn google_does_not_replace_a_password_working_or_locked() {
    let world = World::new().await;
    let email = gmail();
    world.member(&email).await;
    let account = stranger(&email);
    let mut browser = Browser::sign_in(&world, &account).await;
    let refused = |answer: Answer| answer.refused(StatusCode::CONFLICT, "password_required");
    refused(browser.start(&world, "step_up").await);
    sql(LOCK_PASSWORD, &[("email", &email)]);
    refused(browser.start(&world, "step_up").await);
    let methods = browser.get(&world, "/api/me/sign-in-methods").await.body;
    assert_eq!(methods["step_up"], "recovery");

    // The password may also change between the two steps.
    let newcomer = gmail();
    let account = stranger(&newcomer);
    let mut browser = Browser::sign_in(&world, &account).await;
    let answer = browser.approved(&world, "step_up", &account).await;
    sql(LOCK_PASSWORD, &[("email", &newcomer)]);
    refused(browser.complete(&world, &answer).await);
}

/// M3: whoever had the account may have connected a Google account of theirs.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_changed_password_ends_the_link_unless_told_otherwise() {
    let world = World::new().await;
    let email = mailbox("example.test");
    world.member(&email).await;
    let account = stranger(&gmail());
    let mut owner = Browser::log_in_and_step_up(&world, &email).await;
    owner
        .google(&world, "link", &account)
        .await
        .expect(StatusCode::OK);
    set_password(&world, &mut owner, OTHER_PASSWORD, Some(true)).await;
    assert_eq!(world.links(&email), 1);
    owner.step_up(&world, OTHER_PASSWORD).await;
    set_password(&world, &mut owner, PASSWORD, None).await;
    assert_eq!(world.links(&email), 0);
    assert_eq!(world.letters(&email, "google.unlinked").await, 1);
    assert_eq!(world.events(&email, "google.unlinked"), 1);
    // The Google account now starts from nothing.
    let mut intruder = Browser::default();
    let answer = intruder.google(&world, "sign_in", &account).await;
    let answer = answer.expect(StatusCode::OK);
    assert_ne!(answer.body["session"]["user"]["email"], email);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn the_first_password_keeps_the_link_and_then_takes_over() {
    let world = World::new().await;
    let email = gmail();
    let account = stranger(&email);
    let mut browser = Browser::sign_in(&world, &account).await;
    browser
        .google(&world, "step_up", &account)
        .await
        .expect(StatusCode::OK);
    set_password(&world, &mut browser, PASSWORD, None).await;
    assert_eq!(world.links(&email), 1);
    let methods = browser.get(&world, "/api/me/sign-in-methods").await.body;
    assert_eq!(methods["password"], true);
    assert_eq!(methods["step_up"], "password");
    browser
        .start(&world, "step_up")
        .await
        .refused(StatusCode::CONFLICT, "password_required");
    Browser::log_in(&world, &email).await;
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn google_is_disconnected_only_beside_a_working_password() {
    let world = World::new().await;
    let newcomer = gmail();
    let account = stranger(&newcomer);
    let mut browser = Browser::sign_in(&world, &account).await;
    browser
        .send(&world, "DELETE", "/api/me/google", None)
        .await
        .refused(StatusCode::FORBIDDEN, "reauth_required");
    browser
        .google(&world, "step_up", &account)
        .await
        .expect(StatusCode::OK);
    browser
        .send(&world, "DELETE", "/api/me/google", None)
        .await
        .refused(StatusCode::CONFLICT, "password_required");
    assert_eq!(world.links(&newcomer), 1);

    let email = gmail();
    world.member(&email).await;
    let account = stranger(&email);
    let mut elsewhere = Browser::sign_in(&world, &account).await;
    let mut owner = Browser::log_in_and_step_up(&world, &email).await;
    owner
        .send(&world, "DELETE", "/api/me/google", None)
        .await
        .expect(StatusCode::NO_CONTENT);
    assert!(owner.is_signed_in(&world).await);
    assert!(!elsewhere.is_signed_in(&world).await);
    assert_eq!(world.letters(&email, "google.unlinked").await, 1);
    owner
        .send(&world, "DELETE", "/api/me/google", None)
        .await
        .refused(StatusCode::NOT_FOUND, "not_found");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_recovery_ends_the_link_the_sessions_and_the_keys() {
    let world = World::new().await;
    let email = gmail();
    let account = stranger(&email);
    let mut before = Browser::sign_in(&world, &account).await;
    let org = before
        .post(&world, "/api/v1/orgs", json!({"name": "Google fixture"}))
        .await
        .expect(StatusCode::CREATED);
    before
        .google(&world, "step_up", &account)
        .await
        .expect(StatusCode::OK);
    let path = format!(
        "/api/v1/orgs/{}/read-tokens",
        org.body["id"].as_str().expect("org")
    );
    before
        .post(&world, &path, json!({"name": "assistant"}))
        .await
        .expect(StatusCode::CREATED);
    let mut owner = Browser::default();
    world.recover(&email, &mut owner).await;
    assert_eq!(world.links(&email), 0);
    assert_eq!(world.letters(&email, "google.unlinked").await, 1);
    assert!(!before.is_signed_in(&world).await);
    let keys = r#"FROM public.api_read_token t JOIN public."user" u ON u.id=t.user_id WHERE u.email_canonical=:'email' AND t.revoked_at IS NULL"#;
    assert_eq!(count(keys, &[("email", &email)]), 0);
    let methods = owner.get(&world, "/api/me/sign-in-methods").await.body;
    assert_eq!(methods["password"], true);
    assert_eq!(methods["google"], Value::Null);
}

/// The new session replaces the caller's; how it began does not change.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_changed_address_keeps_how_the_session_began() {
    let world = World::new().await;
    let newcomer = gmail();
    let google = Browser::sign_in(&world, &stranger(&newcomer)).await;
    let email = gmail();
    world.member(&email).await;
    let password = Browser::log_in(&world, &email).await;
    for (mut browser, email, method) in
        [(google, newcomer, "google"), (password, email, "password")]
    {
        let target = mailbox("example.test");
        let insert = r#"INSERT INTO public.one_time_token (kind,user_id,token_hash,expires_at,new_email,new_email_canonical,email_change_seq) SELECT 'email_change',id,decode(:'digest','hex'),now()+interval '1 hour',:'target',:'target',email_change_seq FROM public."user" WHERE email_canonical=:'email';"#;
        let token = world.letter_token(insert, &[("email", &email), ("target", &target)]);
        let before = browser.cookies.clone();
        browser
            .post(&world, "/api/auth/email/confirm", json!({"token": token}))
            .await
            .expect(StatusCode::NO_CONTENT);
        assert_ne!(browser.cookies, before, "{method}: a new session");
        assert!(browser.is_signed_in(&world).await);
        let live = r#"FROM public.auth_session s JOIN public."user" u ON u.id=s.user_id WHERE u.email_canonical=:'email' AND s.revoked_at IS NULL AND s.amr=ARRAY[:'method']"#;
        let values = [("email", target.as_str()), ("method", method)];
        assert_eq!(count(live, &values), 1, "{method}");
    }
}

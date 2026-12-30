//! Connecting Google to an account that is signed in.
use super::{Browser, PASSWORD, World, gmail, mailbox, sql, stranger};
use crate::http::{FLOW_COOKIE, SESSION_COOKIE};
use axum::http::StatusCode;
use metrilark_identity::RawToken;

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_link_needs_a_session_with_a_fresh_step_up() {
    let world = World::new().await;
    let email = mailbox("example.test");
    world.member(&email).await;
    Browser::default()
        .start(&world, "link")
        .await
        .refused(StatusCode::UNAUTHORIZED, "unauthorized");
    let mut browser = Browser::log_in(&world, &email).await;
    browser
        .start(&world, "link")
        .await
        .refused(StatusCode::FORBIDDEN, "reauth_required");
    browser.step_up(&world, PASSWORD).await;
    // Any mailbox will do: the person has proven the account by password.
    let account = stranger(&mailbox("workspace.test"));
    let answer = browser.google(&world, "link", &account).await;
    assert_eq!(answer.expect(StatusCode::OK).outcome(), "linked");
    assert_eq!(world.letters(&email, "google.linked").await, 1);
    let again = browser.google(&world, "link", &account).await;
    assert_eq!(again.expect(StatusCode::OK).outcome(), "linked");
    assert_eq!(world.letters(&email, "google.linked").await, 1);
    Browser::sign_in(&world, &account).await;
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_step_up_that_ran_out_meanwhile_stops_the_link() {
    let world = World::new().await;
    let email = mailbox("example.test");
    world.member(&email).await;
    let mut browser = Browser::log_in_and_step_up(&world, &email).await;
    let account = stranger(&gmail());
    let answer = browser.approved(&world, "link", &account).await;
    sql(
        r#"UPDATE public.auth_session s SET reauth_at=now()-interval '11 minutes' FROM public."user" u WHERE u.id=s.user_id AND u.email_canonical=:'email';"#,
        &[("email", &email)],
    );
    browser
        .complete(&world, &answer)
        .await
        .refused(StatusCode::FORBIDDEN, "reauth_required");
    assert_eq!(world.google.requests(), 0);
    assert_eq!(world.links(&email), 0);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_link_started_in_another_session_is_refused() {
    let world = World::new().await;
    let (attacker, victim) = (mailbox("example.test"), mailbox("example.test"));
    world.member(&attacker).await;
    world.member(&victim).await;
    let mut attacking = Browser::log_in_and_step_up(&world, &attacker).await;
    let answer = attacking
        .approved(&world, "link", &stranger(&gmail()))
        .await;
    // Even with the attacker's flow cookie planted beside the victim's session.
    let mut target = Browser::log_in_and_step_up(&world, &victim).await;
    target.cookies.insert(
        FLOW_COOKIE.to_owned(),
        attacking.cookies[FLOW_COOKIE].clone(),
    );
    target.complete(&world, &answer).await.failed();
    // Nor does it finish without any session.
    attacking.cookies.remove(SESSION_COOKIE);
    attacking.csrf = None;
    attacking.complete(&world, &answer).await.failed();
    assert_eq!(world.google.requests(), 0);
    assert_eq!(world.links(&victim), 0);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn one_google_account_and_one_metrilark_account_make_one_pair() {
    let world = World::new().await;
    let (first, second) = (mailbox("example.test"), mailbox("example.test"));
    world.member(&first).await;
    world.member(&second).await;
    let account = stranger(&gmail());
    let mut one = Browser::log_in_and_step_up(&world, &first).await;
    one.google(&world, "link", &account)
        .await
        .expect(StatusCode::OK);
    let mut two = Browser::log_in_and_step_up(&world, &second).await;
    two.google(&world, "link", &account)
        .await
        .refused(StatusCode::CONFLICT, "google_account_conflict");
    one.google(&world, "link", &stranger(&gmail()))
        .await
        .refused(StatusCode::CONFLICT, "google_account_conflict");
    assert_eq!(world.links(&first), 1);
    assert_eq!(world.links(&second), 0);
}

/// M4: an intruder starts a link, the owner recovers the account, and only
/// then does the intruder bring Google's answer.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_link_finished_after_a_recovery_changes_nothing() {
    let world = World::new().await;
    let email = mailbox("example.test");
    world.member(&email).await;
    let mut intruder = Browser::log_in_and_step_up(&world, &email).await;
    let account = stranger(&gmail());
    let answer = intruder.approved(&world, "link", &account).await;
    world.recover(&email, &mut Browser::default()).await;
    // The session is gone, so the router sees an anonymous request.
    intruder.complete(&world, &answer).await.failed();
    // The same order under the row lock, past the router's own look.
    let digest = RawToken::parse(&intruder.cookies[SESSION_COOKIE])
        .expect("session")
        .session_digest();
    let subject = metrilark_identity::google::GoogleSubject::parse(&account.subject);
    let linked = world
        .app
        .auth
        .google_link(&digest, &subject.expect("subject"), [0; 32])
        .await;
    assert!(matches!(
        linked,
        Err(metrilark_storage::auth::GoogleError::Refused)
    ));
    assert_eq!(world.links(&email), 0);
}

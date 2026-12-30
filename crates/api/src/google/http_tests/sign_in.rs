//! Who a Google identity signs in as.
use super::{Browser, PASSWORD, World, count, gmail, mailbox, stranger};
use crate::http::{FLOW_COOKIE, SESSION_COOKIE};
use axum::http::StatusCode;
use metrilark_testkit::fake_google::Account;
use serde_json::{Value, json};

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_gmail_newcomer_gets_an_account_and_returns_to_it_by_subject() {
    let world = World::new().await;
    let email = gmail();
    let mut account = Account {
        name: Some("Reader".into()),
        ..stranger(&email)
    };
    let mut browser = Browser::default();
    let answer = browser.google(&world, "sign_in", &account).await;
    let answer = answer.expect(StatusCode::OK);
    assert_eq!(answer.outcome(), "signed_in");
    assert_eq!(answer.body["return_to"], "/account");
    assert_eq!(answer.body["session"]["user"]["email"], email);
    assert_eq!(answer.body["session"]["user"]["name"], "Reader");
    let session = &answer.body["session"]["session"];
    assert_eq!(session["reauth_valid_until"], Value::Null, "no step-up yet");
    assert!(browser.cookies.contains_key(SESSION_COOKIE));
    assert!(!browser.cookies.contains_key(FLOW_COOKIE));
    assert_eq!(world.events(&email, "google.linked"), 1);
    assert_eq!(world.events(&email, "login.succeeded"), 1);
    let methods = browser.get(&world, "/api/me/sign-in-methods").await.body;
    assert_eq!(methods["password"], false);
    assert_eq!(methods["google_available"], true);
    assert_eq!(methods["step_up"], "google");
    assert!(methods["google"]["connected_at"].is_string());
    let login = json!({"email": email, "password": PASSWORD});
    Browser::default()
        .post(&world, "/api/auth/login", login)
        .await
        .refused(StatusCode::UNAUTHORIZED, "invalid_credentials");

    // The address at Google may change, even to somebody else's here.
    let other = mailbox("example.test");
    world.member(&other).await;
    account.email = other;
    account.email_verified = None;
    let answer = browser.google(&world, "sign_in", &account).await;
    let answer = answer.expect(StatusCode::OK);
    assert_eq!(answer.body["session"]["user"]["email"], email);
    assert_eq!(world.accounts(&email), 1);
    let live = r#"FROM public.auth_session s JOIN public."user" u ON u.id=s.user_id WHERE u.email_canonical=:'email' AND s.revoked_at IS NULL AND s.amr=ARRAY['google']"#;
    assert_eq!(
        count(live, &[("email", &email)]),
        1,
        "the presented session ends with the next sign-in"
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_gmail_owner_with_a_password_is_linked_and_told() {
    let world = World::new().await;
    let email = gmail();
    world.member(&email).await;
    Browser::sign_in(&world, &stranger(&email)).await;
    assert_eq!(world.accounts(&email), 1);
    assert_eq!(world.links(&email), 1);
    assert_eq!(world.letters(&email, "google.linked").await, 1);
    let mut browser = Browser::log_in(&world, &email).await;
    let methods = browser.get(&world, "/api/me/sign-in-methods").await.body;
    assert_eq!(methods["password"], true, "the password still works");
    assert_eq!(methods["step_up"], "password");
    // Another Google account that now has the same mailbox gets nothing.
    Browser::default()
        .google(&world, "sign_in", &stranger(&email))
        .await
        .refused(StatusCode::CONFLICT, "google_account_conflict");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn other_mailboxes_are_confirmed_by_letter_with_one_answer_for_all() {
    let world = World::new().await;
    let known = mailbox("example.test");
    world.member(&known).await;
    // `hd` is what an owner of a lapsed company domain can obtain (M1).
    let hosted = mailbox("example.test");
    world.member(&hosted).await;
    let free = mailbox("example.test");
    let alias = mailbox("googlemail.com");
    let mut answers = Vec::new();
    for (email, domain) in [
        (&known, None),
        (&hosted, Some("example.test")),
        (&free, Some("example.test")),
        (&alias, None),
    ] {
        let account = Account {
            hosted_domain: domain.map(str::to_owned),
            ..stranger(email)
        };
        let mut browser = Browser::default();
        let answer = browser.google(&world, "sign_in", &account).await;
        assert_eq!(answer.outcome(), "confirmation_sent");
        assert!(browser.cookies.is_empty(), "no session of any kind");
        assert_eq!(world.links(email), 0);
        answers.push((answer.status, answer.body));
    }
    assert!(answers.windows(2).all(|pair| pair[0] == pair[1]));
    for email in [&known, &hosted] {
        assert_eq!(world.letters(email, "registration.exists").await, 1);
    }
    for email in [&free, &alias] {
        assert_eq!(world.letters(email, "registration").await, 1);
        assert_eq!(world.accounts(email), 0);
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn an_unverified_address_opens_nothing_and_sends_nothing() {
    let world = World::new().await;
    for verified in [Some(false), None] {
        let email = gmail();
        let account = Account {
            email_verified: verified,
            ..stranger(&email)
        };
        Browser::default()
            .google(&world, "sign_in", &account)
            .await
            .failed();
        assert_eq!(world.accounts(&email), 0);
        assert_eq!(world.letters(&email, "registration").await, 0);
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_pending_registration_does_not_stand_in_the_way() {
    let world = World::new().await;
    let email = gmail();
    Browser::default()
        .post(&world, "/api/auth/register", json!({"email": email}))
        .await
        .expect(StatusCode::ACCEPTED);
    assert_eq!(world.letters(&email, "registration").await, 1);
    Browser::sign_in(&world, &stranger(&email)).await;
    assert_eq!(world.accounts(&email), 1);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_held_or_deleted_account_is_neither_opened_nor_doubled() {
    let world = World::new().await;
    // Found by subject.
    let linked = gmail();
    let account = stranger(&linked);
    Browser::sign_in(&world, &account).await;
    world.hold(&linked);
    Browser::default()
        .google(&world, "sign_in", &account)
        .await
        .failed();
    // Found by address: it must not look like a free one.
    let unlinked = gmail();
    world.member(&unlinked).await;
    world.hold(&unlinked);
    Browser::default()
        .google(&world, "sign_in", &stranger(&unlinked))
        .await
        .failed();
    assert_eq!(world.accounts(&unlinked), 1);
    assert_eq!(world.links(&unlinked), 0);
    // A deleted account takes its link along.
    let deleted = gmail();
    let account = stranger(&deleted);
    let mut browser = Browser::sign_in(&world, &account).await;
    browser
        .google(&world, "step_up", &account)
        .await
        .expect(StatusCode::OK);
    browser
        .send(&world, "DELETE", "/api/me", None)
        .await
        .expect(StatusCode::NO_CONTENT);
    let left = count(
        "FROM public.user_identity WHERE subject=:'subject'",
        &[("subject", &account.subject)],
    );
    assert_eq!(left, 0);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn two_first_sign_ins_at_once_make_one_account() {
    let world = World::new().await;
    for _ in 0..3 {
        let email = gmail();
        let account = stranger(&email);
        let (mut first, mut second) = (Browser::default(), Browser::default());
        let one = first.approved(&world, "sign_in", &account).await;
        let two = second.approved(&world, "sign_in", &account).await;
        let (one, two) = tokio::join!(first.complete(&world, &one), second.complete(&world, &two));
        assert_eq!(one.expect(StatusCode::OK).outcome(), "signed_in");
        assert_eq!(two.expect(StatusCode::OK).outcome(), "signed_in");
        assert_eq!(world.accounts(&email), 1);
        assert_eq!(world.links(&email), 1);
        assert_eq!(world.events(&email, "google.linked"), 1);
    }
}

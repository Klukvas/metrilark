//! The flow itself: who may finish it, and with what.
use super::{Browser, World, gmail, mailbox, stranger};
use crate::http::FLOW_COOKIE;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use metrilark_testkit::fake_google;
use metrilark_testkit::fake_google::Answer as Scripted;
use serde_json::json;
use tower::ServiceExt;

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_flow_that_is_not_this_browsers_never_reaches_google() {
    let world = World::new().await;
    let account = stranger(&gmail());
    let mut browser = Browser::default();
    let answer = browser.approved(&world, "sign_in", &account).await;
    let flow = browser.cookies[FLOW_COOKIE].clone();
    let with = |cookie: Option<String>| Browser {
        cookies: cookie
            .map(|cookie| (FLOW_COOKIE.to_owned(), cookie))
            .into_iter()
            .collect(),
        csrf: None,
    };
    let mut tampered = flow.clone().into_bytes();
    tampered[4] = if tampered[4] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(tampered).expect("ascii");
    let foreign_state = json!({"code": answer["code"], "state": "another-state"});
    // The attacker's own code and state in the victim's browser.
    let mut victim = Browser::default();
    victim.start(&world, "sign_in").await.expect(StatusCode::OK);
    victim.complete(&world, &answer).await.failed();
    assert!(
        victim.cookies.contains_key(FLOW_COOKIE),
        "a stranger's answer does not end the victim's own flow"
    );
    with(None).complete(&world, &answer).await.failed();
    with(Some(tampered))
        .complete(&world, &answer)
        .await
        .failed();
    let doubled = format!("{flow}; {FLOW_COOKIE}={flow}");
    with(Some(doubled)).complete(&world, &answer).await.failed();
    browser.complete(&world, &foreign_state).await.failed();
    assert_eq!(world.google.requests(), 0);
    // The honest browser is still able to finish.
    browser
        .complete(&world, &answer)
        .await
        .expect(StatusCode::OK);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_code_works_once() {
    let world = World::new().await;
    let mut browser = Browser::default();
    let account = stranger(&gmail());
    let answer = browser.approved(&world, "sign_in", &account).await;
    let mut replay = browser.clone();
    browser
        .complete(&world, &answer)
        .await
        .expect(StatusCode::OK);
    browser.complete(&world, &answer).await.failed();
    assert_eq!(
        world.google.requests(),
        1,
        "the finished flow left no cookie"
    );
    replay.complete(&world, &answer).await.failed();
    assert_eq!(world.google.requests(), 2, "Google itself refuses the code");
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn an_id_token_not_meant_for_this_flow_is_refused() {
    let world = World::new().await;
    for scripted in [
        Scripted::WrongNonce,
        Scripted::WrongAudience,
        Scripted::WrongIssuer,
        Scripted::Expired,
    ] {
        world.google.answer(scripted);
        let email = gmail();
        let mut browser = Browser::default();
        let answer = browser.google(&world, "sign_in", &stranger(&email)).await;
        answer.failed();
        assert!(browser.cookies.is_empty(), "{scripted:?} ends the flow");
        assert_eq!(world.accounts(&email), 0);
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn both_steps_refuse_another_origin_and_a_missing_csrf_token() {
    let world = World::new().await;
    let email = mailbox("example.test");
    world.member(&email).await;
    let mut browser = Browser::log_in(&world, &email).await;
    let answer = browser
        .approved(&world, "sign_in", &stranger(&gmail()))
        .await;
    browser.csrf = None;
    browser
        .complete(&world, &answer)
        .await
        .refused(StatusCode::FORBIDDEN, "csrf_invalid");
    browser
        .start(&world, "sign_in")
        .await
        .refused(StatusCode::FORBIDDEN, "csrf_invalid");
    for path in ["/api/auth/google/start", "/api/auth/google/complete"] {
        let request = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::ORIGIN, "https://evil.test")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(answer.to_string()))
            .expect("request");
        let response = world.router.clone().oneshot(request).await;
        assert_eq!(response.expect("response").status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(world.google.requests(), 0);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn the_return_path_never_leaves_the_panel() {
    let world = World::new().await;
    let account = stranger(&gmail());
    for (asked, given) in [
        (Some("/o/one?tab=two"), "/o/one?tab=two"),
        (Some("//evil.test"), "/"),
        (Some("/\\evil.test"), "/"),
        (Some("/%2f%2fevil.test"), "/"),
        (Some("https://evil.test/"), "/"),
        (None, "/"),
    ] {
        let mut browser = Browser::default();
        let started = browser
            .post(
                &world,
                "/api/auth/google/start",
                json!({"intent": "sign_in", "return_to": asked}),
            )
            .await
            .expect(StatusCode::OK);
        let url = started.body["authorization_url"].as_str().expect("address");
        assert!(!url.contains("evil"), "the path stays in the sealed cookie");
        let answer = json!({
            "code": world.google.approve(url, &account),
            "state": fake_google::parameters(url)["state"],
        });
        let answer = browser.complete(&world, &answer).await;
        assert_eq!(answer.expect(StatusCode::OK).body["return_to"], given);
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn each_step_has_its_own_budget_of_ten() {
    let world = World::new().await;
    let mut browser = Browser::default();
    for _ in 0..10 {
        browser
            .start(&world, "sign_in")
            .await
            .expect(StatusCode::OK);
        let answer = json!({"code": "4/none", "state": "none"});
        browser.complete(&world, &answer).await.failed();
    }
    browser
        .start(&world, "sign_in")
        .await
        .refused(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    let answer = json!({"code": "4/none", "state": "none"});
    browser
        .complete(&world, &answer)
        .await
        .refused(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
}

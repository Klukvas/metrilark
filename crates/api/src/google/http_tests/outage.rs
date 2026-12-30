//! Google unavailable, Google switched off, and what the logs keep.
use super::{Browser, World, gmail, stranger};
use crate::http::{self, App};
use axum::http::StatusCode;
use metrilark_core::telemetry::{self, LogFormat};
use metrilark_testkit::fake_google::Answer as Scripted;
use metrilark_testkit::fake_google::CLIENT_SECRET;
use metrilark_testkit::recorder::Recorded;
use serde_json::json;
use std::{
    io::Write,
    sync::{Arc, Mutex},
};
use tracing::instrument::WithSubscriber;

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);
impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("logs").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn an_outage_is_a_503_and_leaves_the_password_path_alone() {
    let world = World::new().await;
    let email = gmail();
    world.member(&email).await;
    for scripted in [
        Scripted::ServerError,
        Scripted::Redirect,
        Scripted::Oversized,
        Scripted::ClientRejected,
        Scripted::Stall,
    ] {
        world.google.answer(scripted);
        let mut browser = Browser::default();
        browser
            .google(&world, "sign_in", &stranger(&email))
            .await
            .refused(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
        assert!(browser.cookies.is_empty(), "{scripted:?} spends the code");
    }
    Browser::log_in(&world, &email).await;
    assert_eq!(world.links(&email), 0);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn all_slots_taken_is_a_503_at_once_and_the_flow_survives() {
    let world = World::new().await;
    let mut browser = Browser::default();
    let account = stranger(&gmail());
    let answer = browser.approved(&world, "sign_in", &account).await;
    let google = world.app.google.as_ref().expect("google");
    let slots: Vec<_> = std::iter::from_fn(|| google.slot()).collect();
    browser
        .complete(&world, &answer)
        .await
        .refused(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
    assert_eq!(world.google.requests(), 0);
    drop(slots);
    browser
        .complete(&world, &answer)
        .await
        .expect(StatusCode::OK);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn switched_off_it_answers_404_but_a_link_can_still_go() {
    let on = World::new().await;
    let email = gmail();
    on.member(&email).await;
    Browser::sign_in(&on, &stranger(&email)).await;
    let mut anyone = Browser::default();
    let methods = anyone.get(&on, "/api/auth/methods").await;
    assert_eq!(methods.body, json!({"google": true}));

    let app = App {
        google: None,
        ..on.app.clone()
    };
    let off = World {
        router: http::router(app.clone()).0,
        app,
        ..on
    };
    let methods = anyone.get(&off, "/api/auth/methods").await;
    assert_eq!(methods.body, json!({"google": false}));
    anyone
        .start(&off, "sign_in")
        .await
        .refused(StatusCode::NOT_FOUND, "not_found");
    anyone
        .complete(&off, &json!({"code": "4/x", "state": "x"}))
        .await
        .refused(StatusCode::NOT_FOUND, "not_found");
    let mut owner = Browser::log_in_and_step_up(&off, &email).await;
    let methods = owner.get(&off, "/api/me/sign-in-methods").await.body;
    assert_eq!(methods["google_available"], false);
    assert!(methods["google"].is_object());
    owner
        .send(&off, "DELETE", "/api/me/google", None)
        .await
        .expect(StatusCode::NO_CONTENT);
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn the_logs_name_the_trouble_and_nothing_else() {
    let world = World::new().await;
    let email = gmail();
    let account = stranger(&email);
    let logs = Captured::default();
    let sink = logs.clone();
    let subscriber = telemetry::subscriber(LogFormat::Json, Some("trace"), move || sink.clone())
        .expect("subscriber");
    let mut seen = Vec::new();
    async {
        for scripted in [
            Scripted::Token,
            Scripted::ServerError,
            Scripted::ClientRejected,
            Scripted::WrongNonce,
        ] {
            world.google.answer(scripted);
            let mut browser = Browser::default();
            let answer = browser.approved(&world, "sign_in", &account).await;
            seen.extend(browser.cookies.values().cloned());
            seen.extend(["code", "state"].map(|key| answer[key].as_str().expect(key).to_owned()));
            let answer = browser.complete(&world, &answer).await;
            let body = answer.body.to_string();
            assert!(!body.contains(&account.subject) && !body.contains("fixture-description"));
        }
    }
    .with_subscriber(subscriber)
    .await;
    let output = String::from_utf8(logs.0.lock().expect("logs").clone()).expect("utf8");
    for code in ["google_exchange_unavailable", "google_client_rejected"] {
        assert!(output.contains(code), "{code}");
    }
    seen.extend([email, account.subject, CLIENT_SECRET.to_owned()]);
    seen.extend(["ya29.", "fixture-description", "eyJ"].map(str::to_owned));
    for secret in seen {
        assert!(!output.contains(&secret), "{secret} is in the logs");
    }
}

/// Codes Google refuses are nearly always made up: a flood of them closes the
/// sign-in for everyone, and the operator hears of it once.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn a_flood_of_refused_codes_closes_the_sign_in_and_is_reported_once() {
    let world = World::new().await;
    for _ in 0..98 {
        assert!(!world.app.rates.record_google_refused_grant());
    }
    let logs = Captured::default();
    let sink = logs.clone();
    let subscriber = telemetry::subscriber(LogFormat::Json, Some("trace"), move || sink.clone())
        .expect("subscriber");
    let recorded = Recorded::default();
    let _local = metrics::set_default_local_recorder(&recorded);
    let account = stranger(&gmail());
    async {
        for closes in [0, 1] {
            let mut browser = Browser::default();
            let mut answer = browser.approved(&world, "sign_in", &account).await;
            answer["code"] = json!("4/made-up");
            browser.complete(&world, &answer).await.failed();
            assert_eq!(recorded.counter("auth_google_sign_in_closed_total"), closes);
        }
        let asked = world.google.requests();
        let mut browser = Browser::default();
        browser
            .google(&world, "sign_in", &account)
            .await
            .refused(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
        assert_eq!(world.google.requests(), asked, "no code leaves the API");
    }
    .with_subscriber(subscriber)
    .await;
    assert_eq!(recorded.counter("auth_google_sign_in_closed_total"), 1);
    let output = String::from_utf8(logs.0.lock().expect("logs").clone()).expect("utf8");
    let reports: Vec<_> = output
        .lines()
        .filter(|line| line.contains("google_refused_codes"))
        .collect();
    assert_eq!(reports.len(), 1);
    assert!(reports[0].contains("google sign-in closed by refused codes"));
    assert!(!output.contains("4/made-up"));
}

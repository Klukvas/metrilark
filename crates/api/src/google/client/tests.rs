//! The exchange against the loopback stand-in, without a database.
use super::*;
use metrilark_identity::google::FlowRequest;
use metrilark_identity::{SessionKeys, google::verify_id_token};
use metrilark_testkit::fake_google::{self, Account, Answer, CLIENT_ID, CLIENT_SECRET, FakeGoogle};

const ORIGIN: &str = "https://app.example.test";

struct Visit {
    client: GoogleClient,
    flow: ReturnedFlow,
    code: SecretString,
}

fn keys() -> SessionKeys {
    let secret = |letter: &str| SecretString::from(letter.repeat(32));
    SessionKeys::new(1, secret("m"), None, secret("s")).expect("keys")
}

fn client(google: &FakeGoogle, secret: &str) -> GoogleClient {
    GoogleClient::at_fake(CLIENT_ID, secret.into(), ORIGIN, google.base()).expect("client")
}

/// A flow the account has approved, ready to be exchanged.
fn visit(google: &FakeGoogle, client: GoogleClient) -> Visit {
    let keys = keys();
    let now = chrono::Utc::now();
    let request = FlowRequest {
        intent: Intent::SignIn,
        session: None,
        return_to: "/",
    };
    let started = keys.start_google_flow(&request, now).expect("flow");
    let url = client.authorization_url(&started, Intent::SignIn);
    let code = google.approve(&url, &Account::new("1001", "reader@gmail.com"));
    let flow = keys
        .return_google_flow(
            started.cookie.expose_secret(),
            started.state.expose_secret(),
            now,
        )
        .expect("returned flow");
    Visit {
        client,
        flow,
        code: code.into(),
    }
}

async fn exchange(visit: &Visit) -> Result<SecretString, ExchangeError> {
    let slot = visit.client.slot().expect("slot");
    visit
        .client
        .exchange(visit.code.clone(), &visit.flow, slot)
        .await
}

#[tokio::test]
async fn a_code_becomes_an_identity_once() {
    let google = FakeGoogle::start().await.expect("fake");
    let visit = visit(&google, client(&google, CLIENT_SECRET));
    let token = exchange(&visit).await.expect("token");
    let identity = verify_id_token(
        token.expose_secret(),
        CLIENT_ID,
        &visit.flow.nonce,
        chrono::Utc::now(),
    )
    .expect("identity");
    assert_eq!(identity.subject.expose(), "1001");
    assert_eq!(exchange(&visit).await.err(), Some(ExchangeError::Refused));
}

#[tokio::test]
async fn every_unusable_answer_is_an_outage() {
    let google = FakeGoogle::start().await.expect("fake");
    for answer in [
        Answer::ServerError,
        Answer::Redirect,
        Answer::Oversized,
        Answer::NoIdToken,
        Answer::ClientRejected,
        Answer::Stall,
    ] {
        google.answer(answer);
        let visit = visit(&google, client(&google, CLIENT_SECRET));
        let requests = google.requests();
        let error = exchange(&visit).await.err();
        assert_eq!(error, Some(ExchangeError::Unavailable), "{answer:?}");
        assert_eq!(
            google.requests(),
            requests + 1,
            "a redirect is not followed"
        );
    }
    google.answer(Answer::Token);
    let visit = visit(&google, client(&google, "another-client-secret"));
    let error = exchange(&visit).await.err();
    assert_eq!(error, Some(ExchangeError::Unavailable));
}

#[tokio::test]
async fn a_fifth_exchange_is_turned_away_at_once() {
    let google = FakeGoogle::start().await.expect("fake");
    let client = client(&google, CLIENT_SECRET);
    let slots: Vec<_> = (0..SLOTS).filter_map(|_| client.slot()).collect();
    assert_eq!(slots.len(), SLOTS);
    assert!(client.slot().is_none());
    drop(slots);
    assert!(client.slot().is_some());
}

#[tokio::test]
async fn a_caller_that_leaves_does_not_free_its_slot_early() {
    let google = FakeGoogle::start().await.expect("fake");
    google.answer(Answer::Stall);
    let visit = visit(&google, client(&google, CLIENT_SECRET));
    let given_up = tokio::time::timeout(Duration::from_millis(200), exchange(&visit)).await;
    assert!(given_up.is_err());
    let free = (0..SLOTS)
        .map_while(|_| visit.client.slot())
        .collect::<Vec<_>>();
    assert_eq!(free.len(), SLOTS - 1);
}

#[test]
fn the_authorization_address_carries_no_secret() {
    let client = GoogleClient::at(
        CLIENT_ID,
        CLIENT_SECRET.into(),
        ORIGIN,
        AUTHORIZE_URL,
        TOKEN_URL,
    )
    .expect("client");
    let session = metrilark_identity::RawToken::generate()
        .expect("token")
        .session_digest();
    for (intent, prompt) in [
        (Intent::SignIn, None),
        (Intent::Link, Some("select_account")),
        (Intent::StepUp, Some("select_account")),
    ] {
        let request = FlowRequest {
            intent,
            session: Some(&session),
            return_to: "/account",
        };
        let flow = keys()
            .start_google_flow(&request, chrono::Utc::now())
            .expect("flow");
        let url = client.authorization_url(&flow, intent);
        assert!(url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"));
        assert!(!url.contains(CLIENT_SECRET) && !url.contains(flow.cookie.expose_secret()));
        let query = fake_google::parameters(&url);
        assert_eq!(query["redirect_uri"], format!("{ORIGIN}{CALLBACK_PATH}"));
        assert_eq!(query.get("prompt").map(String::as_str), prompt);
    }
}

#[test]
fn nothing_is_built_while_the_sign_in_is_off() {
    let off = GoogleClient::from_settings(&GoogleSettings::default(), ORIGIN, None);
    assert!(off.expect("valid").is_none());
}

//! A loopback stand-in for Google's token endpoint (ADR-0014). It holds the
//! client to its side of the protocol: the registered return address, the
//! client secret, PKCE and one use of a code. Tests script what goes wrong.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{Form, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const CLIENT_ID: &str = "123-fixture.apps.googleusercontent.com";
pub const CLIENT_SECRET: &str = "fixture-client-secret";
/// Longer than the client waits for a whole exchange.
const STALL: Duration = Duration::from_secs(20);

/// The Google account that approves a request.
#[derive(Debug, Clone)]
pub struct Account {
    pub subject: String,
    pub email: String,
    /// `None` leaves the claim out.
    pub email_verified: Option<bool>,
    pub name: Option<String>,
    /// The Workspace domain claim.
    pub hosted_domain: Option<String>,
}
impl Account {
    pub fn new(subject: &str, email: &str) -> Self {
        Self {
            subject: subject.to_owned(),
            email: email.to_owned(),
            email_verified: Some(true),
            name: None,
            hosted_domain: None,
        }
    }
}

/// What the token endpoint answers to a correct request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Token,
    WrongNonce,
    WrongAudience,
    WrongIssuer,
    Expired,
    NoIdToken,
    ClientRejected,
    ServerError,
    Redirect,
    Oversized,
    Stall,
}

struct Grant {
    account: Account,
    nonce: String,
    challenge: String,
    redirect_uri: String,
}
struct Script {
    answer: Answer,
    grants: HashMap<String, Grant>,
    issued: usize,
    requests: usize,
}
type Shared = Arc<Mutex<Script>>;

#[derive(Clone)]
pub struct FakeGoogle {
    base: String,
    script: Shared,
}
impl std::fmt::Debug for FakeGoogle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FakeGoogle")
    }
}

impl FakeGoogle {
    /// Listens on a free loopback port until the test's runtime ends.
    pub async fn start() -> std::io::Result<Self> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let base = format!("http://{}", listener.local_addr()?);
        let script = Arc::new(Mutex::new(Script {
            answer: Answer::Token,
            grants: HashMap::new(),
            issued: 0,
            requests: 0,
        }));
        let router = Router::new()
            .route("/token", post(token))
            .with_state(script.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        Ok(Self { base, script })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn answer(&self, answer: Answer) {
        lock(&self.script).answer = answer;
    }

    /// Requests the token endpoint has received.
    pub fn requests(&self) -> usize {
        lock(&self.script).requests
    }

    /// The browser's visit to the authorization page: `account` agrees, and
    /// the return address receives this code. Panics on a request Google
    /// would not accept.
    pub fn approve(&self, authorization_url: &str, account: &Account) -> String {
        let query = parameters(authorization_url);
        let field = |name: &str| {
            query
                .get(name)
                .unwrap_or_else(|| panic!("the authorization request lacks {name}"))
                .clone()
        };
        assert!(authorization_url.starts_with(&format!("{}/authorize?", self.base)));
        assert_eq!(field("client_id"), CLIENT_ID);
        assert_eq!(field("response_type"), "code");
        assert_eq!(field("scope"), "openid email profile");
        assert_eq!(field("code_challenge_method"), "S256");
        assert!(!field("state").is_empty());
        let mut script = lock(&self.script);
        script.issued += 1;
        let code = format!("4/0Afixture-{}", script.issued);
        script.grants.insert(
            code.clone(),
            Grant {
                account: account.clone(),
                nonce: field("nonce"),
                challenge: field("code_challenge"),
                redirect_uri: field("redirect_uri"),
            },
        );
        code
    }
}

fn lock(script: &Shared) -> MutexGuard<'_, Script> {
    script.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The query of an address, decoded.
pub fn parameters(address: &str) -> HashMap<String, String> {
    let query = address.split_once('?').map_or("", |(_, query)| query);
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

async fn token(
    State(script): State<Shared>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let answer = {
        let mut script = lock(&script);
        script.requests += 1;
        script.answer
    };
    if answer == Answer::Stall {
        tokio::time::sleep(STALL).await;
    }
    let field = |name: &str| form.get(name).map_or("", String::as_str);
    if answer == Answer::ClientRejected
        || field("client_id") != CLIENT_ID
        || field("client_secret") != CLIENT_SECRET
    {
        return refusal(StatusCode::UNAUTHORIZED, "invalid_client");
    }
    let grant = lock(&script).grants.remove(field("code"));
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(field("code_verifier")));
    let grant = grant.filter(|grant| {
        field("grant_type") == "authorization_code"
            && grant.challenge == challenge
            && grant.redirect_uri == field("redirect_uri")
    });
    let Some(grant) = grant else {
        return refusal(StatusCode::BAD_REQUEST, "invalid_grant");
    };
    match answer {
        Answer::ServerError => StatusCode::BAD_GATEWAY.into_response(),
        Answer::Redirect => (StatusCode::FOUND, [(header::LOCATION, "/elsewhere")]).into_response(),
        Answer::Oversized => "x".repeat(100_000).into_response(),
        Answer::NoIdToken => Json(json!({"access_token": "ya29.fixture"})).into_response(),
        _ => Json(json!({
            "access_token": "ya29.fixture",
            "expires_in": 3599,
            "token_type": "Bearer",
            "id_token": id_token(&grant, answer),
        }))
        .into_response(),
    }
}

fn refusal(status: StatusCode, error: &str) -> Response {
    let body = json!({"error": error, "error_description": "fixture-description"});
    (status, Json(body)).into_response()
}

fn id_token(grant: &Grant, answer: Answer) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let or = |wrong: Answer, value: &str, right: &str| {
        if answer == wrong { value } else { right }.to_owned()
    };
    let expires = if answer == Answer::Expired {
        now - 1
    } else {
        now + 3600
    };
    let mut claims = json!({
        "iss": or(Answer::WrongIssuer, "https://accounts.evil.test", "https://accounts.google.com"),
        "aud": or(Answer::WrongAudience, "999-other.apps.googleusercontent.com", CLIENT_ID),
        "azp": CLIENT_ID,
        "iat": now,
        "exp": expires,
        "nonce": or(Answer::WrongNonce, "another-nonce", &grant.nonce),
        "sub": grant.account.subject,
        "email": grant.account.email,
    });
    let optional = [
        (
            "email_verified",
            grant.account.email_verified.map(Value::from),
        ),
        ("name", grant.account.name.clone().map(Value::from)),
        ("hd", grant.account.hosted_domain.clone().map(Value::from)),
    ];
    for (name, value) in optional {
        if let Some(value) = value {
            claims[name] = value;
        }
    }
    let part = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
    format!("{}.{}.c2ln", part(&json!({"alg": "RS256"})), part(&claims))
}

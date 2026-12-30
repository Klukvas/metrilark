//! Sign-in with Google through the real router and the owned PostgreSQL
//! fixture; Google is the loopback stand-in of testkit.
use super::GoogleClient;
use crate::http::{self, App};
use crate::passwords::tests::{app, engine, seed};
use crate::tenancy::usage_fixture::psql;
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode, header},
};
use metrilark_identity::{EmailForms, ExposeSecret, RawToken};
use metrilark_testkit::fake_google::{self, Account, CLIENT_ID, CLIENT_SECRET, FakeGoogle};
use serde_json::{Value, json};
use std::{collections::BTreeMap, net::SocketAddr};
use tower::ServiceExt;
use uuid::Uuid;

mod account;
mod contract;
mod flow;
mod link;
mod outage;
mod sign_in;

const ORIGIN: &str = "http://127.0.0.1";
const PASSWORD: &str = "violet copper nebula 91!";
const OTHER_PASSWORD: &str = "copper violet meadow 47!";

/// One API instance with Google switched on. Rate budgets are its own.
struct World {
    google: FakeGoogle,
    app: App,
    router: Router,
}

#[derive(Debug)]
struct Answer {
    status: StatusCode,
    body: Value,
}
impl Answer {
    fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or_default()
    }
    fn outcome(&self) -> &str {
        self.body["outcome"].as_str().unwrap_or_default()
    }
    #[track_caller]
    fn expect(self, status: StatusCode) -> Self {
        assert_eq!(self.status, status, "{}", self.body);
        self
    }
    #[track_caller]
    fn refused(self, status: StatusCode, code: &str) {
        assert_eq!((self.status, self.code()), (status, code), "{}", self.body);
    }
    #[track_caller]
    fn failed(self) {
        self.refused(StatusCode::UNPROCESSABLE_ENTITY, "google_sign_in_failed");
    }
}

/// Cookies and the CSRF token of one browser.
#[derive(Clone, Default)]
struct Browser {
    cookies: BTreeMap<String, String>,
    csrf: Option<String>,
}

impl World {
    async fn new() -> Self {
        let google = FakeGoogle::start().await.expect("fake google");
        let client = GoogleClient::at_fake(CLIENT_ID, CLIENT_SECRET.into(), ORIGIN, google.base());
        let app = App {
            google: Some(client.expect("client")),
            ..app(engine(1, vec![]))
        };
        Self {
            google,
            router: http::router(app.clone()).0,
            app,
        }
    }

    /// An account with a working password.
    async fn member(&self, email: &str) {
        let parsed = EmailForms::parse(email).expect("email");
        let hash = self
            .app
            .passwords
            .hash_new(&PASSWORD.into(), &parsed)
            .await
            .expect("hash");
        seed(email, hash.phc.expose_secret());
    }

    fn accounts(&self, email: &str) -> i64 {
        count(
            r#"FROM public."user" WHERE email_canonical=:'email'"#,
            &[("email", email)],
        )
    }
    fn links(&self, email: &str) -> i64 {
        count(
            r#"FROM public.user_identity i JOIN public."user" u ON u.id=i.user_id WHERE u.email_canonical=:'email'"#,
            &[("email", email)],
        )
    }
    fn events(&self, email: &str, action: &str) -> i64 {
        count(
            r#"FROM public.account_event e JOIN public."user" u ON u.id=e.user_id WHERE u.email_canonical=:'email' AND e.action=:'action'"#,
            &[("email", email), ("action", action)],
        )
    }
    /// Letters by the address they go to: a registration has no user yet.
    async fn letters(&self, email: &str, kind: &str) -> i64 {
        self.app.registration_writes.settle().await;
        count(
            r#"FROM public.notification_outbox o LEFT JOIN public."user" u ON u.id=o.user_id WHERE coalesce(u.email_canonical,o.recipient)=:'email' AND o.kind=:'kind'"#,
            &[("email", email), ("kind", kind)],
        )
    }
    /// The token of a letter sent to this account; `insert` stores its digest.
    fn letter_token(&self, insert: &str, values: &[(&str, &str)]) -> String {
        let token = RawToken::generate().expect("token");
        let digest: String = token
            .digest()
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        sql(insert, &[values, &[("digest", digest.as_str())]].concat());
        token.expose().expose_secret().to_owned()
    }
    async fn recover(&self, email: &str, browser: &mut Browser) {
        let insert = r#"INSERT INTO public.one_time_token (kind,user_id,token_hash,expires_at) SELECT 'recovery',id,decode(:'digest','hex'),now()+interval '1 hour' FROM public."user" WHERE email_canonical=:'email';"#;
        let token = self.letter_token(insert, &[("email", email)]);
        let body = json!({"token": token, "password": OTHER_PASSWORD});
        browser
            .post(self, "/api/auth/recovery/confirm", body)
            .await
            .expect(StatusCode::OK);
    }
    fn hold(&self, email: &str) {
        sql(
            r#"INSERT INTO public.registry_hold (registry_seq,kind,user_id,held_at) SELECT nextval('public.deletion_registry_seq'),'user',id,now() FROM public."user" WHERE email_canonical=:'email';"#,
            &[("email", email)],
        );
    }
}

impl Browser {
    async fn send(
        &mut self,
        world: &World,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Answer {
        let content_type = body.as_ref().map(|_| "application/json");
        let body = body.map(|body| body.to_string().into_bytes());
        self.send_bytes(world, method, path, content_type, body.unwrap_or_default())
            .await
    }
    async fn send_bytes(
        &mut self,
        world: &World,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: Vec<u8>,
    ) -> Answer {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::ORIGIN, ORIGIN);
        if !self.cookies.is_empty() {
            let pairs: Vec<_> = self
                .cookies
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            request = request.header(header::COOKIE, pairs.join("; "));
        }
        if let Some(csrf) = &self.csrf {
            request = request.header("x-csrf-token", csrf);
        }
        if let Some(content_type) = content_type {
            request = request.header(header::CONTENT_TYPE, content_type);
        }
        let mut request = request.body(Body::from(body)).expect("request");
        let peer: SocketAddr = "127.0.0.1:12345".parse().expect("peer");
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = world
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("response");
        self.keep_cookies(response.headers());
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), 65_536).await.expect("body");
        contract::record(method, path, status, &headers, &bytes);
        let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        for session in [&body, &body["session"]] {
            if let Some(csrf) = session["csrf_token"].as_str() {
                self.csrf = Some(csrf.to_owned());
            }
        }
        Answer { status, body }
    }
    fn keep_cookies(&mut self, headers: &axum::http::HeaderMap) {
        for cookie in headers.get_all(header::SET_COOKIE) {
            let cookie = cookie.to_str().expect("cookie");
            assert!(cookie.contains("; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age="));
            let (name, value) = cookie
                .split(';')
                .next()
                .and_then(|pair| pair.split_once('='))
                .expect("cookie pair");
            if value.is_empty() {
                self.cookies.remove(name);
            } else {
                self.cookies.insert(name.to_owned(), value.to_owned());
            }
        }
    }
    async fn post(&mut self, world: &World, path: &str, body: Value) -> Answer {
        self.send(world, "POST", path, Some(body)).await
    }
    async fn get(&mut self, world: &World, path: &str) -> Answer {
        self.send(world, "GET", path, None).await
    }
    async fn log_in(world: &World, email: &str) -> Self {
        let mut browser = Self::default();
        let body = json!({"email": email, "password": PASSWORD});
        browser
            .post(world, "/api/auth/login", body)
            .await
            .expect(StatusCode::OK);
        browser
    }
    async fn log_in_and_step_up(world: &World, email: &str) -> Self {
        let mut browser = Self::log_in(world, email).await;
        browser.step_up(world, PASSWORD).await;
        browser
    }
    async fn step_up(&mut self, world: &World, password: &str) {
        self.post(world, "/api/auth/reauth", json!({"password": password}))
            .await
            .expect(StatusCode::OK);
    }
    async fn start(&mut self, world: &World, intent: &str) -> Answer {
        let body = json!({"intent": intent, "return_to": "/account"});
        self.post(world, "/api/auth/google/start", body).await
    }
    /// Starts a flow and lets `account` approve it: the pair Google returns.
    async fn approved(&mut self, world: &World, intent: &str, account: &Account) -> Value {
        let started = self.start(world, intent).await.expect(StatusCode::OK);
        let url = started.body["authorization_url"].as_str().expect("address");
        json!({
            "code": world.google.approve(url, account),
            "state": fake_google::parameters(url)["state"],
        })
    }
    async fn complete(&mut self, world: &World, answer: &Value) -> Answer {
        self.post(world, "/api/auth/google/complete", answer.clone())
            .await
    }
    async fn google(&mut self, world: &World, intent: &str, account: &Account) -> Answer {
        let answer = self.approved(world, intent, account).await;
        self.complete(world, &answer).await
    }
    async fn sign_in(world: &World, account: &Account) -> Self {
        let mut browser = Self::default();
        let answer = browser.google(world, "sign_in", account).await;
        assert_eq!(answer.expect(StatusCode::OK).outcome(), "signed_in");
        browser
    }
    async fn is_signed_in(&mut self, world: &World) -> bool {
        self.get(world, "/api/session").await.status == StatusCode::OK
    }
}

/// psql quotes the fixture values itself; no SQL is put together here.
fn sql(statement: &str, values: &[(&str, &str)]) -> std::collections::HashMap<String, String> {
    let values: Vec<_> = values
        .iter()
        .map(|(name, value)| (*name, (*value).to_owned()))
        .collect();
    psql("postgres", &values, statement)
}
/// Rows of `from`, a `FROM` clause with its conditions.
fn count(from: &str, values: &[(&str, &str)]) -> i64 {
    let answer = sql(&format!("SELECT 'rows',count(*) {from};"), values);
    answer["rows"].parse().expect("a number")
}
fn mailbox(domain: &str) -> String {
    format!("google-{}@{domain}", Uuid::new_v4().simple())
}
fn gmail() -> String {
    mailbox("gmail.com")
}
fn subject() -> String {
    Uuid::new_v4().as_u128().to_string()
}
/// A Google account of this mailbox that nobody has seen before.
fn stranger(email: &str) -> Account {
    Account::new(&subject(), email)
}

//! HTTP on both ends of the chain: fixture inputs as clients send them, and
//! report requests as the dashboard sends them.
use super::control::{Organization, Tenant, settings};
use crate::{dto, http};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::header::RETRY_AFTER;
use axum::http::{Method, Request};
use metrilark_identity::{
    AuthRateLimiter, DeviceLabels, ExposeSecret, PasswordEngine, PasswordPepper, SessionKeys,
};
use metrilark_ingestion::http::EVENTS_PATH;
use metrilark_storage::auth::PgAuth;
use metrilark_storage::lifecycle_copy::{LifecycleCopy, PutFuture};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

/// The proxy every browser request arrives from; `X-Forwarded-For` carries
/// the fixture's client address (README: `inputs[].client`).
pub const PROXY: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 443);
const ORIGIN: &str = "http://127.0.0.1";
const BODY_LIMIT: usize = 16 << 20;

/// The fixture file again, keeping each `body` as its exact JSON text: the
/// bodies go to HTTP as they are written, not re-serialized.
#[derive(Debug, Deserialize)]
pub struct RawCase {
    #[serde(default)]
    inputs: Vec<RawInput>,
    #[serde(default)]
    additional_projects: Vec<RawPart>,
}

#[derive(Debug, Deserialize)]
struct RawPart {
    inputs: Vec<RawInput>,
}

#[derive(Debug, Deserialize)]
struct RawInput {
    body: Box<RawValue>,
}

impl RawCase {
    pub fn load(path: &Path) -> Self {
        let bytes =
            std::fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        serde_json::from_slice(&bytes).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
    }

    pub fn body(&self, part: usize, index: usize) -> &str {
        let inputs = if part == 0 {
            &self.inputs
        } else {
            &self.additional_projects[part - 1].inputs
        };
        inputs[index].body.get()
    }
}

/// The request of one fixture input, with its credentials and client.
pub fn ingest_request(input: &Value, body: &str, tenant: &Tenant) -> Request<Body> {
    let environment = input["environment"].as_str().expect("environment");
    let (_, credentials) = tenant
        .environments
        .get(environment)
        .unwrap_or_else(|| panic!("input of unknown environment {environment}"));
    let builder = Request::builder()
        .method(Method::POST)
        .uri(EVENTS_PATH)
        .header("content-type", "application/json");
    let mut builder = match input["source_class"].as_str().expect("source_class") {
        "public_browser" => builder.header("x-metrilark-project", &credentials.public_id),
        "trusted_server" => builder.header(
            "authorization",
            format!("Bearer {}", credentials.backend_secret),
        ),
        other => panic!("unknown source_class {other}"),
    };
    let client = &input["client"];
    if let Some(agent) = client["user_agent"].as_str() {
        builder = builder.header("user-agent", agent);
    }
    // `ip: null`: the server could not determine an address, so there is no
    // peer at all (README: visitor_id NULL).
    if let Some(ip) = client["ip"].as_str() {
        builder = builder
            .header("x-forwarded-for", ip)
            .extension(ConnectInfo(PROXY));
    }
    builder
        .body(Body::from(body.to_owned()))
        .expect("ingest request")
}

pub async fn call(router: &Router, request: Request<Body>) -> (u16, Value) {
    call_with_retry_after(router, request).await.0
}

/// An answer and its `Retry-After` in whole seconds, when it carries one.
pub async fn call_with_retry_after(
    router: &Router,
    request: Request<Body>,
) -> ((u16, Value), Option<u64>) {
    let response = router.clone().oneshot(request).await.expect("response");
    let status = response.status().as_u16();
    let retry_after = response.headers().get(RETRY_AFTER).map(|value| {
        value
            .to_str()
            .ok()
            .and_then(|seconds| seconds.parse().ok())
            .unwrap_or_else(|| panic!("{status}: Retry-After {value:?} is not seconds"))
    });
    let bytes = to_bytes(response.into_body(), BODY_LIMIT)
        .await
        .expect("body");
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            panic!(
                "{status}: not JSON ({error}): {}",
                String::from_utf8_lossy(&bytes)
            )
        })
    };
    ((status, body), retry_after)
}

/// The `expected.ingest` view of a response (fixtures/README.md
/// «expected.ingest»; the same projection as the ingestion contract test).
pub fn project_ingest(input: &Value, (status, body): (u16, Value)) -> Value {
    let mut projected = json!({"seq": input["seq"], "http_status": status});
    if status == 202 {
        projected["results"] = body["results"].clone();
    } else {
        let event = json!({
            "index": 0,
            "event_id": input["body"]["event_id"],
            "status": if status == 409 { "conflict" } else { "rejected" },
            "code": body["code"],
        });
        projected["results"] = json!([event]);
        projected["error_code"] = body["code"].clone();
        // Error.details is outside the format. README: the only such input
        // is 21#7 (`business_key` from a browser); a different `details` is
        // added to the projection, so the comparison shows it.
        let browser_key = input["body"].get("business_key").is_some()
            && input["source_class"] == "public_browser";
        if browser_key
            && body["details"]
                != json!({"fields": [{"path": "/business_key", "code": "browser_source"}]})
        {
            projected["details"] = body["details"].clone();
        }
    }
    projected
}

#[derive(Debug)]
struct UnusedCopy;
impl LifecycleCopy for UnusedCopy {
    fn put<'a>(&'a self, _: &'a str, _: Vec<u8>) -> PutFuture<'a> {
        panic!("golden reports never write lifecycle copies")
    }
}

/// The query API of the case under `cp_api` and `query_ro`, called as the
/// owner's dashboard session.
pub struct Api {
    router: Router,
    cookie: String,
    csrf: String,
    organization: String,
    project: String,
}

impl Api {
    pub fn new(
        control: &PgConnectOptions,
        organization: &Organization,
        project: Uuid,
        stream: &str,
    ) -> Self {
        let auth = PgAuth::new(&settings(control, "cp_api")).expect("cp_api");
        let keys = Arc::new(
            SessionKeys::new(
                1,
                "fixture-master-key-32-characters-minimum".into(),
                None,
                "fixture-suppression-key-32-characters".into(),
            )
            .expect("session keys"),
        );
        let digest = organization.session.session_digest();
        let csrf = keys.csrf(&digest).expose_secret().to_owned();
        let app = http::App {
            tenancy: auth.tenancy(keys.clone()),
            auth,
            keys,
            plan: Arc::new(metrilark_control::plan::StubPlan),
            copy: Arc::new(UnusedCopy),
            passwords: PasswordEngine::new(
                PasswordPepper {
                    kid: 1,
                    secret: "fixture-pepper-key-32-characters-minimum".into(),
                },
                vec![],
            )
            .expect("passwords"),
            rates: Arc::new(AuthRateLimiter::new().expect("rates")),
            login_failures: Arc::new(crate::passwords::failures::FailureWrites::new()),
            recovery_writes: Arc::new(crate::passwords::failures::FailureWrites::recovery()),
            registration_writes: Arc::new(crate::passwords::failures::FailureWrites::registration()),
            devices: Arc::new(DeviceLabels::new().expect("devices")),
            google: None,
            origin: ORIGIN.into(),
            trusted_proxies: vec![],
            query_ch: Some(super::warehouse::query_ro()),
            checkpoint_stream: stream.into(),
            report_queue: Arc::new(crate::reports::ReportQueue::new()),
            downloads: crate::exports::download::Downloads::unused(),
            billing: Default::default(),
        };
        let (router, _) = http::router(app);
        Self {
            router,
            cookie: format!(
                "__Host-mlk_session={}",
                organization.session.expose().expose_secret()
            ),
            csrf,
            organization: dto::typeid("org", organization.id),
            project: dto::typeid("prj", project),
        }
    }

    /// `expected.reports[].request` as an HTTP GET of the dashboard.
    pub async fn request(&self, request: &Value) -> (u16, Value) {
        let uri = self.uri(request);
        let request = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .header("cookie", &self.cookie)
            .header("origin", ORIGIN)
            .header("x-csrf-token", &self.csrf)
            .body(Body::empty())
            .expect("report request");
        call(&self.router, request).await
    }

    fn uri(&self, request: &Value) -> String {
        let operation = request["operation"].as_str().expect("operation");
        let path = &request["path"];
        let mut url = url::Url::parse(ORIGIN).expect("origin");
        {
            let mut segments = url.path_segments_mut().expect("base path");
            segments.extend(["api", "v1", "orgs", &self.organization]);
            // The portfolio is the organization's: no project segment.
            if operation == "getPortfolioReport" {
                segments.extend(["reports", "portfolio"]);
            } else {
                segments.extend(["projects", &self.project, "reports"]);
            }
            match operation {
                "getPortfolioReport" => &mut segments,
                "getOverviewReport" => segments.push("overview"),
                "getGoalsReport" => segments.push("goals"),
                "getTimeseriesReport" => segments.push("timeseries"),
                "getRealtimeReport" => segments.push("realtime"),
                "getRangeEstimate" => segments.push("range-estimate"),
                "getBreakdownReport" => segments
                    .push("breakdown")
                    .push(path["dimension"].as_str().expect("path.dimension")),
                "getFunnelReport" => segments
                    .push("funnels")
                    .push(path["funnel_id"].as_str().expect("path.funnel_id")),
                other => panic!("operation {other} is not mounted"),
            };
        }
        {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in request["query"].as_object().expect("query") {
                let values = match value {
                    Value::Array(items) => items.clone(),
                    other => vec![other.clone()],
                };
                for value in values {
                    let text = match value {
                        Value::String(text) => text,
                        other => other.to_string(),
                    };
                    pairs.append_pair(key, &text);
                }
            }
        }
        match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        }
    }
}

//! A webhook endpoint for tests that stand in for the API: it records each
//! delivery (signature header and raw body) and answers 200.

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use metrilark_billing::fake::SIGNATURE_HEADER;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

const PATH: &str = "/api/v1/billing/webhooks/fake";

/// One request as the API would see it.
#[derive(Debug, Clone)]
pub struct Delivery {
    pub signature: Option<String>,
    pub content_type: Option<String>,
    pub body: Bytes,
}

#[derive(Debug)]
pub struct Receiver {
    url: String,
    deliveries: mpsc::UnboundedReceiver<Delivery>,
}

impl Receiver {
    /// Listens on a free loopback port until the runtime stops.
    pub async fn start() -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}{PATH}", listener.local_addr()?);
        let (sink, deliveries) = mpsc::unbounded_channel();
        let app = Router::new().route(PATH, post(record)).with_state(sink);
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok(Self { url, deliveries })
    }

    /// Value for `METRILARK__FAKE_PROVIDER__WEBHOOK_URL`.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The next delivery, or `None` if none arrives `within`.
    pub async fn next(&mut self, within: Duration) -> Option<Delivery> {
        tokio::time::timeout(within, self.deliveries.recv())
            .await
            .ok()
            .flatten()
    }
}

async fn record(
    State(sink): State<mpsc::UnboundedSender<Delivery>>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let text = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let delivery = Delivery {
        signature: text(SIGNATURE_HEADER),
        content_type: text("content-type"),
        body,
    };
    match sink.send(delivery) {
        Ok(()) => StatusCode::OK,
        // The test stopped listening: tell the sender, as a down API would.
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

/// An answer of [`call`]: status, `Content-Security-Policy` and body text.
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub csp: Option<String>,
    pub body: String,
}

/// One plain HTTP call from a test: `POST` with a JSON body when `json` is
/// given, otherwise an empty one; `GET` without a body.
pub async fn call(
    method: &str,
    url: &str,
    json: Option<serde_json::Value>,
) -> Result<Answer, Box<dyn std::error::Error + Send + Sync>> {
    use http_body_util::{BodyExt, Full};
    use hyper_util::client::legacy::Client;
    use hyper_util::rt::TokioExecutor;

    let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();
    let mut builder = axum::http::Request::builder().method(method).uri(url);
    let body = match json {
        Some(json) => {
            builder = builder.header("content-type", "application/json");
            Bytes::from(json.to_string())
        }
        None => Bytes::new(),
    };
    let response = client.request(builder.body(Full::new(body))?).await?;
    let status = response.status().as_u16();
    let csp = response
        .headers()
        .get("content-security-policy")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let bytes = response.into_body().collect().await?.to_bytes();
    Ok(Answer {
        status,
        csp,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

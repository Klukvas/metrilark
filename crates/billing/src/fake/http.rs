//! Plain HTTP/1.1 calls to the `fake-provider` process with one deadline per
//! call (D-13). Only status classes leave this module: the provider body is
//! never logged or carried in an error.

use crate::adapter::AdapterError;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::header::CONTENT_TYPE;
use hyper::{Method, Request, StatusCode, Uri};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use serde::de::DeserializeOwned;
use std::time::Duration;

/// Largest provider answer read; the fake answers with a few hundred bytes.
const RESPONSE_MAX_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub(super) struct ProviderClient {
    origin: String,
    client: Client<HttpConnector, Full<Bytes>>,
    timeout: Duration,
}

impl std::fmt::Debug for ProviderClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderClient")
            .field("origin", &self.origin)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl ProviderClient {
    pub(super) fn new(origin: String, timeout: Duration) -> Self {
        let client = Client::builder(TokioExecutor::new()).build_http();
        Self {
            origin,
            client,
            timeout,
        }
    }

    pub(super) fn with_timeout(self, timeout: Duration) -> Self {
        Self { timeout, ..self }
    }

    /// A call whose answer carries nothing the adapter needs.
    pub(super) async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<(), AdapterError> {
        self.exchange(method, path, body).await.map(drop)
    }

    /// A call whose answer is a JSON document of type `T`.
    pub(super) async fn read<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<T, AdapterError> {
        let bytes = self.exchange(method, path, body).await?;
        serde_json::from_slice(&bytes).map_err(|_| AdapterError::InvalidResponse)
    }

    async fn exchange(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<Bytes, AdapterError> {
        let request = self.request(method, path, body)?;
        tokio::time::timeout(self.timeout, self.round_trip(request))
            .await
            .unwrap_or(Err(AdapterError::Unavailable))
    }

    fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<Request<Full<Bytes>>, AdapterError> {
        // The origin is checked at construction and every path segment is a
        // provider reference of `[A-Za-z0-9_-]`, so the URI always parses.
        let uri: Uri = format!("{}{path}", self.origin)
            .parse()
            .map_err(|_| AdapterError::InvalidResponse)?;
        let builder = Request::builder().method(method).uri(uri);
        let request = match body {
            Some(json) => builder
                .header(CONTENT_TYPE, "application/json")
                .body(Full::new(Bytes::from(json.to_string()))),
            None => builder.body(Full::new(Bytes::new())),
        };
        request.map_err(|_| AdapterError::InvalidResponse)
    }

    async fn round_trip(&self, request: Request<Full<Bytes>>) -> Result<Bytes, AdapterError> {
        let response = self
            .client
            .request(request)
            .await
            .map_err(|_| AdapterError::Unavailable)?;
        classify(response.status())?;
        let collected = Limited::new(response.into_body(), RESPONSE_MAX_BYTES)
            .collect()
            .await
            .map_err(|_| AdapterError::InvalidResponse)?;
        Ok(collected.to_bytes())
    }
}

/// 2xx — done; 429 and 5xx — the provider is down for now; any other 4xx —
/// it declined the call; anything else is not an answer the fake gives.
fn classify(status: StatusCode) -> Result<(), AdapterError> {
    if status.is_success() {
        Ok(())
    } else if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        Err(AdapterError::Unavailable)
    } else if status.is_client_error() {
        Err(AdapterError::Refused)
    } else {
        Err(AdapterError::InvalidResponse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_map_to_adapter_errors() {
        let rows = [
            (200, Ok(())),
            (201, Ok(())),
            (204, Ok(())),
            (302, Err(AdapterError::InvalidResponse)),
            (404, Err(AdapterError::Refused)),
            (409, Err(AdapterError::Refused)),
            (422, Err(AdapterError::Refused)),
            (429, Err(AdapterError::Unavailable)),
            (500, Err(AdapterError::Unavailable)),
            (503, Err(AdapterError::Unavailable)),
        ];
        for (code, expected) in rows {
            let status = StatusCode::from_u16(code).expect("valid status");
            assert_eq!(classify(status), expected, "{code}");
        }
    }
}

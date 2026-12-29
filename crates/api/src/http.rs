use crate::{bearer, error::ApiError, operations};
use axum::{
    Extension, Router,
    body::Body,
    extract::{ConnectInfo, MatchedPath, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{MethodFilter, on},
};
use metrilark_control::plan::PlanInterface;
use metrilark_identity::{
    AuthRateLimiter, DeviceLabels, PasswordEngine, RawToken, SessionDigest, SessionKeys,
};
use metrilark_storage::auth::{PgAuth, SessionView};
use metrilark_storage::clickhouse::AnalyticsHttp;
use metrilark_storage::lifecycle_copy::LifecycleCopy;
use metrilark_storage::tenancy::{PgTenancy, ReadToken};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

#[derive(Clone)]
pub struct App {
    pub auth: PgAuth,
    pub tenancy: PgTenancy,
    /// Plan interface stub until 2-03/4-04 (ticket 1-05).
    pub plan: Arc<dyn PlanInterface>,
    /// Writer of the `lifecycle/` copy; a cancel commits only after it (ADR-0007 п. 11).
    pub copy: Arc<dyn LifecycleCopy>,
    pub keys: Arc<SessionKeys>,
    pub passwords: PasswordEngine,
    pub rates: Arc<AuthRateLimiter>,
    pub login_failures: Arc<crate::passwords::failures::FailureWrites>,
    pub recovery_writes: Arc<crate::passwords::failures::FailureWrites>,
    /// Separate from recovery: a registration flood must not reject recovery.
    pub registration_writes: Arc<crate::passwords::failures::FailureWrites>,
    pub devices: Arc<DeviceLabels>,
    /// Absent while the sign-in with Google is off (ADR-0014).
    pub google: Option<crate::google::GoogleClient>,
    pub origin: String,
    pub trusted_proxies: Vec<IpAddr>,
    /// Report-path ClickHouse client (`query_ro`). Absent in unit fixtures.
    pub query_ch: Option<AnalyticsHttp>,
    /// `processing.stream` for checkpoint watermark lookups.
    pub checkpoint_stream: String,
    /// Per-tenant report admission (ADR-0004 §12); separate from ingestion.
    pub report_queue: Arc<crate::reports::ReportQueue>,
    /// Configured payment providers (4-04); empty in a release build.
    pub billing: crate::billing::Providers,
    /// The `exports` bucket and the download streams of this process (4-06 S12).
    pub downloads: crate::exports::download::Downloads,
}
impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthApp([REDACTED])")
    }
}
#[derive(Clone, Debug)]
pub struct RequestId(pub String);

#[derive(Clone, Debug)]
pub struct Session {
    pub digest: SessionDigest,
    pub view: SessionView,
}
#[derive(Clone, Copy, Debug)]
pub struct Operation {
    pub name: &'static str,
    pub path: &'static str,
    pub method: MethodFilter,
    pub verb: &'static str,
    pub authenticated: bool,
}
pub const OPERATIONS: &[Operation] = &[
    Operation {
        name: "getSession",
        path: "/api/session",
        method: MethodFilter::GET,
        verb: "GET",
        authenticated: true,
    },
    Operation {
        name: "login",
        path: "/api/auth/login",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: false,
    },
    Operation {
        name: "logout",
        path: "/api/auth/logout",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: true,
    },
    Operation {
        name: "register",
        path: "/api/auth/register",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: false,
    },
    Operation {
        name: "confirmRegistration",
        path: "/api/auth/register/confirm",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: false,
    },
    Operation {
        name: "requestRecovery",
        path: "/api/auth/recovery",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: false,
    },
    Operation {
        name: "confirmRecovery",
        path: "/api/auth/recovery/confirm",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: false,
    },
    Operation {
        name: "reauthenticate",
        path: "/api/auth/reauth",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: true,
    },
    Operation {
        name: "confirmEmailChange",
        path: "/api/auth/email/confirm",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: false,
    },
    Operation {
        name: "getMe",
        path: "/api/me",
        method: MethodFilter::GET,
        verb: "GET",
        authenticated: true,
    },
    Operation {
        name: "updateMe",
        path: "/api/me",
        method: MethodFilter::PATCH,
        verb: "PATCH",
        authenticated: true,
    },
    Operation {
        name: "changePassword",
        path: "/api/me/password",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: true,
    },
    Operation {
        name: "requestEmailChange",
        path: "/api/me/email",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: true,
    },
    Operation {
        name: "cancelEmailChange",
        path: "/api/me/email",
        method: MethodFilter::DELETE,
        verb: "DELETE",
        authenticated: true,
    },
    Operation {
        name: "listMySessions",
        path: "/api/me/sessions",
        method: MethodFilter::GET,
        verb: "GET",
        authenticated: true,
    },
    Operation {
        name: "revokeMySession",
        path: "/api/me/sessions/{session_id}",
        method: MethodFilter::DELETE,
        verb: "DELETE",
        authenticated: true,
    },
    Operation {
        name: "revokeOtherSessions",
        path: "/api/me/sessions/revoke-others",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: true,
    },
    Operation {
        name: "listMySecurityEvents",
        path: "/api/me/security-events",
        method: MethodFilter::GET,
        verb: "GET",
        authenticated: true,
    },
    Operation {
        name: "getAuthMethods",
        path: "/api/auth/methods",
        method: MethodFilter::GET,
        verb: "GET",
        authenticated: false,
    },
    Operation {
        name: "startGoogle",
        path: "/api/auth/google/start",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: false,
    },
    Operation {
        name: "completeGoogle",
        path: "/api/auth/google/complete",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: false,
    },
    Operation {
        name: "getMySignInMethods",
        path: "/api/me/sign-in-methods",
        method: MethodFilter::GET,
        verb: "GET",
        authenticated: true,
    },
    Operation {
        name: "disconnectGoogle",
        path: "/api/me/google",
        method: MethodFilter::DELETE,
        verb: "DELETE",
        authenticated: true,
    },
];

pub fn router(app: App) -> (Router, Vec<&'static str>) {
    let mut registered = metrilark_server::RegisteredRouter::new();
    for operation in all_operations() {
        registered = registered.route(operation.path, on(operation.method, dispatch));
    }
    let (router, routes) = registered.into_parts();
    let router = router
        .fallback(|Extension(id): Extension<RequestId>| async move {
            ApiError::new(StatusCode::NOT_FOUND, "not_found").with_request_id(id.0)
        })
        .layer(Extension(app.clone()))
        .layer(middleware::from_fn_with_state(app, policy));
    (router, routes)
}
/// Auth operations of 1-04, the organization operations of 1-05 and its two
/// anonymous invitation token routes.
pub(crate) fn all_operations() -> impl Iterator<Item = &'static Operation> {
    OPERATIONS
        .iter()
        .chain(crate::tenancy::routes::TENANCY_OPERATIONS)
        .chain(crate::tenancy::routes::INVITATION_TOKEN_OPERATIONS)
        .chain(crate::tenancy::routes::ACCOUNT_OPERATIONS)
        .chain(crate::reports::REPORT_OPERATIONS)
        .chain(crate::billing::BILLING_OPERATIONS)
        .chain(crate::exports::EXPORT_OPERATIONS)
}
fn operation(request: &Request) -> Option<Operation> {
    let matched = request.extensions().get::<MatchedPath>()?.as_str();
    all_operations().copied().find(|op| {
        op.path == matched
            && (op.verb == request.method().as_str()
                || (request.method() == Method::HEAD && op.verb == "GET"))
    })
}
async fn dispatch(Extension(app): Extension<App>, request: Request) -> Response {
    let Some(op) = operation(&request) else {
        return ApiError::new(StatusCode::NOT_FOUND, "not_found").into_response();
    };
    let id = request
        .extensions()
        .get::<RequestId>()
        .map(|id| id.0.clone());
    match operations::run(&app, op.name, request).await {
        Ok(response) => response,
        Err(error) => match id {
            Some(id) => error.with_request_id(id).into_response(),
            None => error.into_response(),
        },
    }
}
fn origin(headers: &HeaderMap, expected: &str) -> bool {
    if headers.get_all(header::ORIGIN).iter().count() > 1
        || headers.get_all("sec-fetch-site").iter().count() > 1
    {
        return false;
    }
    if headers.get(header::ORIGIN).is_some_and(|v| v == "null") {
        return false;
    }
    // An Origin that is present is always compared, whatever Fetch Metadata
    // says: the two signals must agree rather than one vouching for the other.
    let origin_matches = headers
        .get(header::ORIGIN)
        .map(|value| value.as_bytes() == expected.as_bytes());
    match (headers.get("sec-fetch-site"), origin_matches) {
        (_, Some(false)) => false,
        (Some(site), _) => site == "same-origin",
        (None, matches) => matches == Some(true),
    }
}
pub(crate) fn json_type(headers: &HeaderMap) -> bool {
    if headers.get_all(header::CONTENT_TYPE).iter().count() != 1 {
        return false;
    }
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| {
            let mut parts = s.split(';');
            parts
                .next()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
                && parts.all(|part| part.trim().eq_ignore_ascii_case("charset=utf-8"))
        })
}
pub(crate) const SESSION_COOKIE: &str = "__Host-mlk_session";
/// One sign-in flow with Google, sealed (`metrilark_identity::google`).
pub(crate) const FLOW_COOKIE: &str = "__Host-mlk_google";
fn cookie(headers: &HeaderMap) -> Option<RawToken> {
    RawToken::parse(cookie_value(headers, SESSION_COOKIE)?).ok()
}
/// A repeated cookie is nobody's: a sibling site may have set one of the two.
pub(crate) fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut found = None;
    for header in headers.get_all(header::COOKIE) {
        // A cookie with non-ASCII bytes from a sibling site must not hide our session.
        let Ok(header) = header.to_str() else {
            continue;
        };
        for pair in header.split(';') {
            // A valueless cookie set by a sibling site must not hide our session.
            let Some((key, value)) = pair.trim().split_once('=') else {
                continue;
            };
            if key == name {
                if found.is_some() {
                    return None;
                }
                found = Some(value);
            }
        }
    }
    found
}
async fn policy(State(app): State<App>, mut request: Request, next: Next) -> Response {
    let (id, generated) = match metrilark_server::request_id(request.headers()) {
        Some(id) => (id.to_owned(), false),
        None => (uuid::Uuid::new_v4().to_string(), true),
    };
    tracing::Span::current().record("request_id", id.as_str());
    if generated {
        tracing::info!(target: "metrilark_api::auth", code = "request_id_generated", "request id generated");
    }
    request.extensions_mut().insert(RequestId(id.clone()));
    let op = operation(&request);
    let result = prepare(&app, &mut request, op).await;
    let mut response = match result {
        Ok(()) => {
            let session = request.extensions().get::<Session>().cloned();
            let token = request.extensions().get::<ReadToken>().cloned();
            let skip_touch =
                op.is_some_and(|op| matches!(op.name, "getSession" | "login" | "requestRecovery"));
            let response = next.run(request).await;
            if !skip_touch
                && !response.status().is_server_error()
                && let Some(session) = session
                && app.auth.session(&session.digest, true).await.is_err()
            {
                // The response is already final; a missed activity touch only delays idle expiry.
                tracing::warn!(target: "metrilark_api::auth", code = "session_touch_failed", "session touch failed");
            }
            if !response.status().is_server_error()
                && let Some(token) = token
                && app.tenancy.record_read_token_use(&token).await.is_err()
            {
                tracing::warn!(target: "metrilark_api::auth", code = "read_token_use_failed", "read token use not recorded");
            }
            response
        }
        Err(error) => error.with_request_id(id.clone()).into_response(),
    };
    response.headers_mut().insert(
        "x-request-id",
        HeaderValue::from_str(&id).expect("validated UUID"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
async fn prepare(app: &App, request: &mut Request, op: Option<Operation>) -> Result<(), ApiError> {
    // A provider webhook is authenticated by its signature alone: no Origin,
    // CSRF or session applies, and its body is read by the handler (4-04 S6).
    if op.is_some_and(|op| op.name == crate::billing::webhook::OPERATION) {
        return Ok(());
    }
    let unsafe_method = !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    // Origin rejection precedes body allocation and all anonymous auth work.
    if unsafe_method && !origin(request.headers(), &app.origin) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "csrf_invalid"));
    }
    if unsafe_method {
        let limit = operations::body_limit(op.map(|op| op.name).unwrap_or_default());
        let content_type = request.headers().contains_key(header::CONTENT_TYPE);
        let declared_length = operations::declared_length(request.headers());
        let request_id = request
            .extensions()
            .get::<RequestId>()
            .map(|id| id.0.clone());
        let body = std::mem::replace(request.body_mut(), Body::empty());
        let bytes =
            operations::read_body(body, limit, declared_length, request_id.as_deref()).await?;
        if (content_type || !bytes.is_empty()) && !json_type(request.headers()) {
            return Err(ApiError::new(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
            ));
        }
        *request.body_mut() = Body::from(bytes);
    }
    if let Some(token) = bearer::authenticate(app, request.headers(), op).await? {
        request.extensions_mut().insert(token);
        return Ok(());
    }
    if let Some(token) = cookie(request.headers()) {
        let digest = token.session_digest();
        if let Some(view) = app.auth.session(&digest, false).await? {
            if unsafe_method {
                let token = request
                    .headers()
                    .get("x-csrf-token")
                    .and_then(|v| v.to_str().ok())
                    .filter(|_| request.headers().get_all("x-csrf-token").iter().count() == 1);
                if !token.is_some_and(|token| app.keys.verify_csrf(&digest, token)) {
                    return Err(ApiError::new(StatusCode::FORBIDDEN, "csrf_invalid"));
                }
            }
            request.extensions_mut().insert(Session { digest, view });
        }
    }
    if op.is_some_and(|op| op.authenticated) && request.extensions().get::<Session>().is_none() {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized"));
    }
    Ok(())
}
pub fn client_ip(app: &App, request: &Request) -> IpAddr {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|v| v.0.ip())
        .unwrap_or(IpAddr::from([127, 0, 0, 1]));
    // Several header lines join as one list; the last line holds the proxy's entry.
    let forwarded = request
        .headers()
        .get_all("x-forwarded-for")
        .iter()
        .next_back()
        .and_then(|v| v.to_str().ok());
    forwarded_client(peer, &app.trusted_proxies, forwarded)
}
/// Trusts `X-Forwarded-For` only from a configured proxy, and then only its right-most
/// entry: that is the one the proxy appended, earlier entries are client-controlled.
fn forwarded_client(peer: IpAddr, trusted: &[IpAddr], forwarded: Option<&str>) -> IpAddr {
    if !trusted.contains(&peer) {
        return peer;
    }
    forwarded
        .and_then(|value| value.rsplit(',').next())
        .and_then(|last| last.trim().parse().ok())
        .unwrap_or(peer)
}
pub fn set_cookie(response: &mut Response, raw: &RawToken, view: &SessionView) {
    use metrilark_identity::ExposeSecret;
    let max_age = (view.absolute_expires_at - chrono::Utc::now())
        .num_seconds()
        .max(0);
    let value = format!(
        "__Host-mlk_session={}; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}",
        raw.expose().expose_secret()
    );
    if let Ok(header) = HeaderValue::from_str(&value) {
        response.headers_mut().insert(header::SET_COOKIE, header);
    }
}
pub fn clear_cookie(response: &mut Response) {
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static(
            "__Host-mlk_session=; Secure; HttpOnly; SameSite=Lax; Path=/; Max-Age=0",
        ),
    );
    response.headers_mut().insert(
        "clear-site-data",
        HeaderValue::from_static("\"cache\", \"storage\""),
    );
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn forwarded_for_uses_only_the_trusted_proxys_right_most_entry() {
        let proxy = IpAddr::from([10, 0, 0, 2]);
        let client = IpAddr::from([203, 0, 113, 7]);
        let header = Some("198.51.100.1, 203.0.113.7");
        assert_eq!(forwarded_client(proxy, &[proxy], header), client);
        assert_eq!(
            forwarded_client(proxy, &[proxy], Some(" 203.0.113.7 ")),
            client
        );
        assert_eq!(
            forwarded_client(client, &[proxy], header),
            client,
            "untrusted peer"
        );
        assert_eq!(forwarded_client(proxy, &[proxy], Some("garbage")), proxy);
        assert_eq!(forwarded_client(proxy, &[proxy], None), proxy);
        let v6 = IpAddr::from([0x2001, 0xdb8, 0, 0, 0, 0, 0, 7]);
        assert_eq!(
            forwarded_client(proxy, &[proxy], Some("10.1.1.1, 2001:db8::7")),
            v6
        );
    }
    #[test]
    fn a_valueless_cookie_does_not_hide_the_session_cookie() {
        let raw = RawToken::generate().expect("token");
        let value = format!(
            "foo; __Host-mlk_session={}",
            metrilark_identity::ExposeSecret::expose_secret(&raw.expose())
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&value).expect("header"),
        );
        assert!(cookie(&headers).is_some());
    }
    #[test]
    fn a_repeated_cookie_is_refused() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("__Host-mlk_google=one; other=x"),
        );
        assert_eq!(cookie_value(&headers, FLOW_COOKIE), Some("one"));
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("__Host-mlk_google=two"),
        );
        assert_eq!(cookie_value(&headers, FLOW_COOKIE), None);
    }
    #[test]
    fn origin_is_exact_and_metadata_never_accepts_null() {
        let mut h = HeaderMap::new();
        assert!(!origin(&h, "https://example.test"));
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://example.test"),
        );
        assert!(origin(&h, "https://example.test"));
        assert!(!origin(&h, "https://example.test/"));
        h.insert("sec-fetch-site", HeaderValue::from_static("same-site"));
        assert!(!origin(&h, "https://example.test"));
        h.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        h.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(!origin(&h, "https://example.test"));
    }
    #[test]
    fn origin_is_compared_whenever_present_even_with_same_origin_metadata() {
        const EXPECTED: &str = "https://example.test";
        let request = |site: Option<&'static str>, sent_origin: Option<&'static str>| {
            let mut h = HeaderMap::new();
            if let Some(site) = site {
                h.insert("sec-fetch-site", HeaderValue::from_static(site));
            }
            if let Some(sent_origin) = sent_origin {
                h.insert(header::ORIGIN, HeaderValue::from_static(sent_origin));
            }
            origin(&h, EXPECTED)
        };
        let matching = Some(EXPECTED);
        let foreign = Some("https://foreign.test");
        let other_port = Some("https://example.test:8443");
        // Fixed by SEC-07: same-origin metadata no longer vouches for a wrong Origin.
        assert!(!request(Some("same-origin"), foreign));
        assert!(!request(Some("same-origin"), other_port));
        assert!(!request(Some("same-origin"), Some("https://example.test/")));
        // Unchanged neighbours.
        assert!(request(Some("same-origin"), matching));
        assert!(request(Some("same-origin"), None));
        assert!(!request(Some("same-origin"), Some("null")));
        for site in ["same-site", "cross-site", "none"] {
            assert!(
                !request(Some(site), matching),
                "{site} with a matching Origin"
            );
            assert!(
                !request(Some(site), foreign),
                "{site} with a foreign Origin"
            );
            assert!(!request(Some(site), None), "{site} without Origin");
        }
        assert!(request(None, matching));
        assert!(!request(None, foreign));
        assert!(!request(None, Some("null")));
        assert!(!request(None, None));
        // A repeated header is refused even when every copy is acceptable.
        let mut doubled = HeaderMap::new();
        doubled.append(header::ORIGIN, HeaderValue::from_static(EXPECTED));
        doubled.append(header::ORIGIN, HeaderValue::from_static(EXPECTED));
        assert!(!origin(&doubled, EXPECTED));
    }
    #[test]
    fn content_type_is_only_json() {
        let mut h = HeaderMap::new();
        for value in [
            "text/html",
            "application/jsonp",
            "application/json; charset=iso-8859-1",
        ] {
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static(value));
            assert!(!json_type(&h));
        }
        for value in ["application/json", "application/json; charset=utf-8"] {
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static(value));
            assert!(json_type(&h));
        }
    }
    #[test]
    fn inventory_is_exact() {
        assert_eq!(OPERATIONS.len(), 23);
        let names = OPERATIONS
            .iter()
            .map(|o| o.name)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(names.len(), 23);
        assert!(!names.contains("deleteMe"));
    }
}

#[cfg(test)]
mod body_tests;

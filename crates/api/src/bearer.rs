//! `Authorization: Bearer mlk_rt_…` (ADR-0013): a read token instead of the
//! session cookie, on a closed list of report reads. Any other route sees such
//! a request as an anonymous one.
use crate::{
    error::ApiError,
    http::{App, Operation, SESSION_COOKIE, Session},
};
use axum::http::{HeaderMap, StatusCode, header};
use metrilark_control::read_token::lookup_hash;
use metrilark_storage::{projects::ReportReader, tenancy::ReadToken};
use uuid::Uuid;

/// The only operations a read token opens. A new route is closed to tokens
/// until it is named here and marked `readToken` in the OpenAPI contract.
pub(crate) const READ_TOKEN_OPERATIONS: [&str; 11] = [
    "listProjects",
    "listGoals",
    "listFunnels",
    "listDimensions",
    "getOverviewReport",
    "getTimeseriesReport",
    "getBreakdownReport",
    "getGoalsReport",
    "getFunnelReport",
    "getRealtimeReport",
    "getPortfolioReport",
];

fn accepts(operation: Operation) -> bool {
    operation.verb == "GET" && READ_TOKEN_OPERATIONS.contains(&operation.name)
}

/// Who makes a request: the panel's session or a read token.
#[derive(Debug, Clone, Copy)]
pub enum Caller<'a> {
    Session(&'a Session),
    Token(&'a ReadToken),
}

impl<'a> Caller<'a> {
    pub fn user_id(self) -> Uuid {
        match self {
            Self::Session(session) => session.view.user.id,
            Self::Token(token) => token.user(),
        }
    }

    /// The admission every storage read repeats in its own snapshot.
    pub fn reader(self) -> ReportReader<'a> {
        match self {
            Self::Session(session) => (&session.digest).into(),
            Self::Token(token) => token.into(),
        }
    }

    /// For what a token never does, even if a route were listed by mistake.
    pub fn session(self) -> Result<&'a Session, ApiError> {
        match self {
            Self::Session(session) => Ok(session),
            Self::Token(_) => Err(unauthorized()),
        }
    }
}

impl<'a> From<&'a Session> for Caller<'a> {
    fn from(session: &'a Session) -> Self {
        Self::Session(session)
    }
}

fn unauthorized() -> ApiError {
    ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized")
}

enum Presented<'a> {
    Nothing,
    /// A bearer that cannot be read: repeated headers or non-ASCII bytes.
    Unreadable,
    Token(&'a str),
}

/// Schemes other than `Bearer` are none of this module's business.
fn presented(headers: &HeaderMap) -> Presented<'_> {
    const SCHEME: &[u8] = b"bearer";
    let is_bearer = |value: &[u8]| {
        value
            .get(..SCHEME.len())
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case(SCHEME))
            && matches!(value.get(SCHEME.len()), None | Some(b' ' | b'\t'))
    };
    let values = || headers.get_all(header::AUTHORIZATION).iter();
    if !values().any(|value| is_bearer(value.as_bytes())) {
        return Presented::Nothing;
    }
    let mut all = values();
    match (all.next().map(|value| value.to_str()), all.next()) {
        (Some(Ok(value)), None) => Presented::Token(value[SCHEME.len()..].trim_matches(' ')),
        _ => Presented::Unreadable,
    }
}

/// A session cookie of any shape, a malformed or repeated one included.
fn has_session_cookie(headers: &HeaderMap) -> bool {
    headers.get_all(header::COOKIE).iter().any(|value| {
        value.as_bytes().split(|byte| *byte == b';').any(|pair| {
            pair.split(|byte| *byte == b'=')
                .next()
                .is_some_and(|name| name.trim_ascii() == SESSION_COOKIE.as_bytes())
        })
    })
}

/// The live token behind the request's bearer, or None when the request goes
/// on without one: no bearer, or a route closed to tokens, where only the
/// absence of a session counts. Two identities at once are refused anywhere.
pub(crate) async fn authenticate(
    app: &App,
    headers: &HeaderMap,
    operation: Option<Operation>,
) -> Result<Option<ReadToken>, ApiError> {
    let presented = presented(headers);
    if matches!(presented, Presented::Nothing) {
        return Ok(None);
    }
    if has_session_cookie(headers) {
        return Err(unauthorized());
    }
    if !operation.is_some_and(accepts) {
        return Ok(None);
    }
    let Presented::Token(raw) = presented else {
        return Err(unauthorized());
    };
    let hash = lookup_hash(raw).ok_or_else(unauthorized)?;
    let token = app.tenancy.read_token(&hash).await?;
    token.map(Some).ok_or_else(unauthorized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::all_operations;
    use axum::http::HeaderValue;
    use metrilark_control::authz::{Requirement, Role, StepUp, rule_for};
    use std::collections::BTreeSet;

    fn headers(name: header::HeaderName, values: &[&[u8]]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(&name, HeaderValue::from_bytes(value).expect("header"));
        }
        headers
    }

    /// Driven by the mounted routes: a new one is closed unless listed, and a
    /// listed one must be a viewer's GET without step-up.
    #[test]
    fn tokens_open_exactly_the_listed_viewer_reads() {
        let open: BTreeSet<&str> = all_operations()
            .copied()
            .filter(|operation| accepts(*operation))
            .map(|operation| operation.name)
            .collect();
        assert_eq!(open, BTreeSet::from(READ_TOKEN_OPERATIONS));
        for name in open {
            let rule = rule_for(name).expect("matrix row");
            assert_eq!(rule.requirement, Requirement::AtLeast(Role::Viewer));
            assert_eq!(rule.step_up, StepUp::Never, "{name}");
        }
    }

    /// The contract marks the same operations, each beside the session.
    #[test]
    fn the_contract_marks_the_same_operations() {
        let contract = include_str!("../../../docs/contracts/api.openapi.yaml");
        let mut current = "";
        let mut marked = BTreeSet::new();
        for line in contract.lines() {
            if let Some(name) = line.trim().strip_prefix("operationId: ") {
                current = name;
            }
            if line.contains("readToken: []") {
                assert_eq!(
                    line.trim(),
                    "security: [{ session: [] }, { readToken: [] }]"
                );
                assert!(marked.insert(current), "{current} marked twice");
            }
        }
        assert_eq!(marked, BTreeSet::from(READ_TOKEN_OPERATIONS));
    }

    #[test]
    fn only_one_readable_bearer_is_a_token() {
        let auth = |values: &[&[u8]]| headers(header::AUTHORIZATION, values);
        for values in [&[][..], &[&b"Basic YTpi"[..]], &[b"Bearerx y"], &[b""]] {
            assert!(matches!(presented(&auth(values)), Presented::Nothing));
        }
        for values in [
            &[&b"Bearer a"[..], b"Bearer b"][..],
            &[b"Basic YTpi", b"Bearer b"],
            &[b"Bearer \xff"],
        ] {
            assert!(matches!(presented(&auth(values)), Presented::Unreadable));
        }
        for (value, token) in [
            (&b"Bearer abc"[..], "abc"),
            (b"bearer  abc", "abc"),
            (b"BEARER", ""),
        ] {
            let headers = auth(&[value]);
            assert!(matches!(presented(&headers), Presented::Token(t) if t == token));
        }
    }

    #[test]
    fn a_malformed_session_cookie_still_counts_as_one() {
        for value in [
            &b"__Host-mlk_session=x"[..],
            b"a=1; __Host-mlk_session=",
            b"__Host-mlk_session",
            b"\xff=1;  __Host-mlk_session=a=b",
        ] {
            assert!(has_session_cookie(&headers(header::COOKIE, &[value])));
        }
        for value in [&b"a=__Host-mlk_session"[..], b"__Host-mlk_session2=x", b""] {
            assert!(!has_session_cookie(&headers(header::COOKIE, &[value])));
        }
    }
}

use super::{
    body_budget::{BodyBudget, Reservation},
    response::HttpError,
};
use crate::validation::BODY_LIMIT;
use axum::{
    body::Body,
    http::{HeaderMap, header},
};
use http_body_util::BodyExt;
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

pub const INFLIGHT_BODY_BYTES: usize = 64 * 1024 * 1024;
pub const BODY_TIMEOUT: Duration = Duration::from_secs(8);

pub(super) fn content_type(headers: &HeaderMap, query_public: bool) -> Result<(), HttpError> {
    if headers.contains_key(header::CONTENT_ENCODING) {
        return Err(unsupported());
    }
    let mut values = headers.get_all(header::CONTENT_TYPE).iter();
    let value = values
        .next()
        .and_then(|v| v.to_str().ok())
        .ok_or_else(unsupported)?;
    if values.next().is_some() {
        return Err(unsupported());
    }
    let (media, parameter) = value
        .split_once(';')
        .map_or((value, None), |(media, parameter)| (media, Some(parameter)));
    let expected = if query_public {
        "text/plain"
    } else {
        "application/json"
    };
    if !trim_ows(media).eq_ignore_ascii_case(expected)
        || parameter.is_some_and(|parameter| !utf8_charset(parameter))
    {
        return Err(unsupported());
    }
    Ok(())
}
fn trim_ows(value: &str) -> &str {
    value.trim_matches([' ', '\t'])
}
fn utf8_charset(parameter: &str) -> bool {
    let Some((name, value)) = parameter.split_once('=') else {
        return false;
    };
    if !trim_ows(name).eq_ignore_ascii_case("charset") {
        return false;
    }
    let value = trim_ows(value).as_bytes();
    if value.first() != Some(&b'"') {
        return value.iter().all(|byte| token_byte(*byte)) && value.eq_ignore_ascii_case(b"utf-8");
    }
    quoted_value(value).is_some_and(|value| value.eq_ignore_ascii_case(b"utf-8"))
}
fn token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}
fn quoted_value(value: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = value[1..].iter().copied();
    let mut decoded = Vec::new();
    while let Some(byte) = bytes.next() {
        match byte {
            b'"' => return bytes.next().is_none().then_some(decoded),
            b'\\' => {
                let escaped = bytes.next()?;
                if !matches!(escaped, b'\t' | b' '..=b'~' | 0x80..=0xff) {
                    return None;
                }
                decoded.push(escaped);
            }
            b'\t' | b' ' | b'!' | b'#'..=b'[' | b']'..=b'~' | 0x80..=0xff => {
                decoded.push(byte);
            }
            _ => return None,
        }
    }
    None
}
fn unsupported() -> HttpError {
    HttpError::new(415, "unsupported_media_type")
}

pub(super) struct BodyRead {
    pub bytes: Vec<u8>,
    pub completed: Instant,
    _permit: Reservation,
}

pub(super) async fn read(
    body: Body,
    budget: Arc<BodyBudget>,
    organization: Uuid,
) -> Result<BodyRead, HttpError> {
    // Full-request reservations bound even unknown/chunked bodies, without
    // waiting for memory or polling a body when the budget is exhausted.
    let permit = budget.reserve(organization)?;
    let started = Instant::now();
    let result = tokio::time::timeout(BODY_TIMEOUT, frames(body)).await;
    metrics::histogram!("ingest_body_read_duration_seconds")
        .record(started.elapsed().as_secs_f64());
    let (bytes, completed) = result.map_err(|_| HttpError::new(408, "request_timeout"))??;
    Ok(BodyRead {
        bytes,
        completed,
        _permit: permit,
    })
}
async fn frames(mut body: Body) -> Result<(Vec<u8>, Instant), HttpError> {
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| HttpError::new(400, "invalid_payload"))?;
        if let Ok(data) = frame.into_data() {
            if data.len() > BODY_LIMIT - bytes.len() {
                return Err(HttpError::new(413, "payload_too_large"));
            }
            bytes.extend_from_slice(&data);
        }
    }
    let completed = Instant::now();
    Ok((bytes, completed))
}

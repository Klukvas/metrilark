use super::{
    control::{Credential, KeyChannel},
    response::HttpError,
};
use crate::{ids, journal::EnvKind};
use axum::http::{HeaderMap, Uri};
use secrecy::{ExposeSecret, SecretString};
use std::borrow::Cow;

// Step 0 of ADR-0010 §2 (amendment 2-25): at most 4096 raw bytes after `?`,
// inclusive, before any percent-decoding (`%xx` costs 3 bytes).
const RAW_QUERY_LIMIT: usize = 4096;
// A nonempty pair costs at least one byte plus '&' between pairs. This bound
// permits every size-valid query, including repeated/invalid sdk values.
const QUERY_PAIR_LIMIT: usize = RAW_QUERY_LIMIT.div_ceil(2);

#[derive(Default)]
struct QueryFields<'a> {
    pid: Option<Cow<'a, str>>,
    repeated_pid: bool,
    diagnostic: bool,
    repeated_dt: bool,
    secret_public: bool,
}
impl<'a> QueryFields<'a> {
    fn parse(query: &'a str) -> Self {
        let mut fields = Self::default();
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()).take(QUERY_PAIR_LIMIT) {
            match key.as_ref() {
                "pid" => {
                    // Inspect every pid, even after a duplicate: 403 must still
                    // win over 400 for all queries within the raw byte limit.
                    fields.secret_public |= secret_prefix(value.as_bytes());
                    if fields.pid.is_some() {
                        fields.repeated_pid = true;
                    } else {
                        fields.pid = Some(value);
                    }
                }
                "dt" => {
                    fields.repeated_dt |= fields.diagnostic;
                    fields.diagnostic = true;
                }
                // sdk (including duplicates) never rejects a request. Unknown
                // fields and token values are not retained or collected.
                _ => {}
            }
        }
        fields
    }
}

pub(super) struct Authorization {
    pub credential: Credential,
    pub diagnostic: bool,
}
impl std::fmt::Debug for Authorization {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Authorization([redacted])")
    }
}

pub(super) struct CredentialInput {
    channel: KeyChannel,
    raw: Option<SecretString>,
    pub query_public: bool,
    diagnostic: bool,
}
impl CredentialInput {
    pub fn authorize(self) -> Result<Authorization, HttpError> {
        let raw = self.raw.ok_or_else(HttpError::unauthorized)?;
        let normalized = normalize(self.channel, raw.expose_secret())?;
        let environment = if normalized.expose_secret().starts_with("mlk_prod_") {
            EnvKind::Production
        } else {
            EnvKind::Staging
        };
        Ok(Authorization {
            credential: Credential::new(self.channel, environment, normalized),
            diagnostic: self.diagnostic,
        })
    }
}

pub(super) fn extract(headers: &HeaderMap, uri: &Uri) -> Result<CredentialInput, HttpError> {
    let query = uri.query().unwrap_or_default();
    // Step 0 precedes even wrong-channel detection, which requires
    // percent-decoding pid: an `sk` in an oversized tail gives 400, not 403.
    // No lookup, body poll or input-derived error; the response and the metric
    // carry neither the query nor its length.
    if query.len() > RAW_QUERY_LIMIT {
        metrics::counter!("ingest_rejected_total", "reason" => "query_too_long", "channel" => "unknown")
            .increment(1);
        return Err(HttpError::new(400, "invalid_payload"));
    }
    let fields = QueryFields::parse(query);
    // Raw bytes must be scanned before ASCII decoding can discard obs-text.
    wrong_channels(fields.secret_public, headers)?;
    let public_count = headers.get_all("x-metrilark-project").iter().count();
    let bearer_count = headers.get_all("authorization").iter().count();
    let channels = usize::from(fields.pid.is_some())
        + usize::from(public_count > 0)
        + usize::from(bearer_count > 0);
    if channels == 0 {
        return Err(HttpError::unauthorized());
    }
    if channels > 1 || fields.repeated_pid {
        return Err(HttpError::new(400, "invalid_payload"));
    }
    if fields.repeated_dt {
        return Err(HttpError::new(400, "diagnostic_token_invalid"));
    }
    let channel = if bearer_count > 0 {
        KeyChannel::Backend
    } else {
        KeyChannel::Public
    };
    let raw = fields.pid.as_deref().or_else(|| {
        if public_count > 0 {
            single_ascii(headers, "x-metrilark-project", public_count)
        } else {
            single_ascii(headers, "authorization", bearer_count)
        }
    });
    Ok(CredentialInput {
        channel,
        // Malformed/repeated headers remain unauthorized, after media validation.
        raw: raw.map(|value| SecretString::from(value.to_owned())),
        query_public: fields.pid.is_some(),
        diagnostic: fields.diagnostic || headers.contains_key("x-metrilark-diagnostic"),
    })
}
fn single_ascii<'a>(headers: &'a HeaderMap, name: &str, count: usize) -> Option<&'a str> {
    (count == 1)
        .then(|| headers.get(name).and_then(|value| value.to_str().ok()))
        .flatten()
}
fn wrong_channels(query_secret_public: bool, headers: &HeaderMap) -> Result<(), HttpError> {
    let secret_public = query_secret_public
        || headers
            .get_all("x-metrilark-project")
            .iter()
            .any(|raw| secret_prefix(raw.as_bytes()));
    let public_bearer = headers
        .get_all("authorization")
        .iter()
        .filter_map(|raw| bearer_bytes(raw.as_bytes()))
        .any(|raw| raw.starts_with(b"mlk_prod_pk_") || raw.starts_with(b"mlk_stg_pk_"));
    if secret_public || public_bearer {
        return Err(HttpError::new(403, "wrong_key_type"));
    }
    Ok(())
}
fn secret_prefix(raw: &[u8]) -> bool {
    raw.starts_with(b"mlk_prod_sk_") || raw.starts_with(b"mlk_stg_sk_")
}
fn bearer_bytes(raw: &[u8]) -> Option<&[u8]> {
    let separator = raw.iter().position(|byte| *byte == b' ')?;
    let (scheme, value) = raw.split_at(separator);
    scheme
        .eq_ignore_ascii_case(b"bearer")
        .then_some(&value[1..])
}
fn bearer(raw: &str) -> Option<&str> {
    let (scheme, value) = raw.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then_some(value)
}
fn normalize(channel: KeyChannel, raw: &str) -> Result<SecretString, HttpError> {
    match channel {
        KeyChannel::Public => ids::normalize_public(raw, "pk")
            .map(SecretString::from)
            .map_err(|_| HttpError::unauthorized()),
        KeyChannel::Backend => {
            let value = bearer(raw).ok_or_else(HttpError::unauthorized)?;
            ids::parse_backend(value).map_err(|_| HttpError::unauthorized())?;
            Ok(SecretString::from(value.to_owned()))
        }
    }
}

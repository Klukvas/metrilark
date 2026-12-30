use crate::error::ApiError;
use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use metrilark_identity::{ExposeSecret, SessionDigest, SessionKeys};
use metrilark_storage::auth::{SessionView, UserView};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Login {
    pub email: String,
    pub password: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Email {
    pub email: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenPassword {
    pub token: String,
    pub password: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Password {
    pub password: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewPassword {
    pub new_password: String,
    /// Keep the Google link, which a password change otherwise removes.
    #[serde(default)]
    pub keep_google: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Token {
    pub token: String,
}

pub fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|error| match error.classify() {
        serde_json::error::Category::Syntax | serde_json::error::Category::Eof => {
            ApiError::new(StatusCode::BAD_REQUEST, "invalid_payload")
        }
        _ => ApiError::field("/", "invalid"),
    })
}
pub fn user(user: &UserView) -> Value {
    json!({"id":typeid("usr",user.id),"email":user.email.raw(),"name":user.name,"created_at":user.created_at,"trial_available":user.trial_available,"email_change_pending":user.email_change_pending})
}
pub fn session(view: &SessionView, digest: &SessionDigest, keys: &SessionKeys) -> Value {
    json!({
        "user":user(&view.user),"csrf_token":keys.csrf(digest).expose_secret(),"authz_version":view.user.authz_version,
        "session":{"id":typeid("ses",view.public_id),"created_at":view.created_at,"idle_expires_at":view.idle_expires_at,"absolute_expires_at":view.absolute_expires_at,"reauth_valid_until":view.reauthenticated_until},"organizations":[]
    })
}
const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
pub fn typeid(prefix: &str, id: Uuid) -> String {
    let mut value = id.as_u128();
    let mut chars = [b'0'; 26];
    for c in chars.iter_mut().rev() {
        *c = ALPHABET[(value & 31) as usize];
        value >>= 5;
    }
    format!(
        "{prefix}_{}",
        std::str::from_utf8(&chars).expect("ASCII alphabet")
    )
}
pub fn parse_id(prefix: &str, value: &str) -> Option<Uuid> {
    let value = value.strip_prefix(prefix)?.strip_prefix('_')?;
    if value.len() != 26 || value.as_bytes()[0] > b'7' {
        return None;
    }
    let mut bits = 0_u128;
    for c in value.bytes() {
        bits = bits
            .checked_mul(32)?
            .checked_add(ALPHABET.iter().position(|b| *b == c)? as u128)?;
    }
    let id = Uuid::from_u128(bits);
    (typeid(prefix, id) == format!("{prefix}_{value}")).then_some(id)
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    user: Uuid,
    at: DateTime<Utc>,
    id: Uuid,
}
pub fn cursor(user: Uuid, at: DateTime<Utc>, id: Uuid, keys: &SessionKeys) -> String {
    scoped_cursor(SECURITY_EVENTS, user, at, id, keys)
}
pub fn decode_cursor(raw: &str, user: Uuid, keys: &SessionKeys) -> Option<(DateTime<Utc>, Uuid)> {
    decode_scoped_cursor(SECURITY_EVENTS, raw, user, keys)
}
const CURSOR_SCOPES: [&str; 3] = [SECURITY_EVENTS, AUDIT_EVENTS, EXPORTS];
pub const SECURITY_EVENTS: &str = "security-events";
pub const AUDIT_EVENTS: &str = "audit-events";
pub const EXPORTS: &str = "exports";
/// A page cursor signed for one list (`scope`) of one owner: a user's security
/// events, an organization's audit or a user's export jobs. A cursor of
/// another list or owner fails.
pub fn scoped_cursor(
    scope: &str,
    user: Uuid,
    at: DateTime<Utc>,
    id: Uuid,
    keys: &SessionKeys,
) -> String {
    debug_assert!(CURSOR_SCOPES.contains(&scope));
    let bytes = serde_json::to_vec(&Cursor { user, at, id }).expect("static cursor schema");
    let raw = URL_SAFE_NO_PAD.encode(bytes);
    let mac = URL_SAFE_NO_PAD.encode(keys.limit_mac(&format!("{scope}:{raw}")));
    format!("{raw}.{mac}")
}
pub fn decode_scoped_cursor(
    scope: &str,
    raw: &str,
    user: Uuid,
    keys: &SessionKeys,
) -> Option<(DateTime<Utc>, Uuid)> {
    if raw.len() > 512 {
        return None;
    }
    let (payload, mac) = raw.split_once('.')?;
    // Fixed sized MAC comparison uses the identity verifier's constant-time primitive.
    let expected = keys.limit_mac(&format!("{scope}:{payload}"));
    let actual = URL_SAFE_NO_PAD.decode(mac).ok()?;
    if actual.len() != 32
        || !bool::from(subtle::ConstantTimeEq::ct_eq(
            expected.as_slice(),
            actual.as_slice(),
        ))
    {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
    if URL_SAFE_NO_PAD.encode(&bytes) != payload {
        return None;
    }
    let value: Cursor = serde_json::from_slice(&bytes).ok()?;
    if value.user != user || scoped_cursor(scope, value.user, value.at, value.id, keys) != raw {
        return None;
    }
    Some((value.at, value.id))
}
/// `cursor` and `limit` query parameters of a page (OpenAPI `CursorQuery`,
/// `PageLimitQuery`): each at most once, nothing else, limit 1..=100, default 20.
pub fn page(query: &str) -> Result<(Option<String>, u32), ApiError> {
    let mut cursor = None;
    let mut limit = None;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "cursor" if cursor.is_none() => cursor = Some(value.into_owned()),
            "limit" if limit.is_none() => {
                if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(ApiError::field("/limit", "invalid"));
                }
                limit = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| ApiError::field("/limit", "invalid"))?,
                );
            }
            _ => return Err(ApiError::field("/query", "invalid")),
        }
    }
    let limit = limit.unwrap_or(20);
    if !(1..=100).contains(&limit) {
        return Err(ApiError::field("/limit", "invalid"));
    }
    Ok((cursor, limit))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn current_user_and_session_include_trial_and_email_change_status() {
        use metrilark_identity::{EmailForms, RawToken, SecretString};
        let keys = SessionKeys::new(
            1,
            SecretString::from("fake-dto-master-key-32-characters-minimum"),
            None,
            SecretString::from("fake-dto-suppression-key-32-characters"),
        )
        .expect("keys");
        let digest = RawToken::generate().expect("token").session_digest();
        let now = Utc::now();
        for trial_available in [true, false] {
            let view = SessionView {
                user: UserView {
                    id: Uuid::from_u128(42),
                    email: EmailForms::parse("dto@example.test").expect("email"),
                    name: None,
                    created_at: now,
                    authz_version: 1,
                    trial_available,
                    email_change_pending: !trial_available,
                },
                public_id: Uuid::from_u128(43),
                created_at: now,
                idle_expires_at: now + chrono::Duration::days(7),
                absolute_expires_at: now + chrono::Duration::days(30),
                reauthenticated_until: None,
            };
            let current_user = user(&view.user);
            assert_eq!(current_user["trial_available"], trial_available);
            assert_eq!(current_user["email_change_pending"], !trial_available);
            assert_eq!(session(&view, &digest, &keys)["user"], current_user);
        }
    }

    #[test]
    fn ids_are_canonical_and_type_bound() {
        let id = Uuid::from_u128(u128::MAX);
        assert_eq!(parse_id("ses", &typeid("ses", id)), Some(id));
        for bad in [
            "ses_80000000000000000000000000",
            "ses_0000000000000000000000000I",
            "usr_00000000000000000000000000",
            "ses_00000000000000000000000000x",
        ] {
            assert_eq!(parse_id("ses", bad), None);
        }
    }
    #[test]
    fn malformed_json_and_schema_errors_have_distinct_statuses() {
        assert_eq!(
            parse::<Email>(b"{").err().expect("error").status,
            StatusCode::BAD_REQUEST
        );
        for body in [
            b"{\"email\":7}".as_slice(),
            b"{\"email\":\"a@b.c\",\"unknown\":true}",
            b"{\"email\":\"a@b.c\",\"email\":\"x@y.z\"}",
        ] {
            assert_eq!(
                parse::<Email>(body).err().expect("error").status,
                StatusCode::UNPROCESSABLE_ENTITY
            );
        }
    }
    #[test]
    fn cursors_reject_tampering_and_other_users() {
        use metrilark_identity::SecretString;
        let keys = SessionKeys::new(
            1,
            SecretString::from("fake-cursor-master-key-32-characters-minimum"),
            None,
            SecretString::from("fake-cursor-suppression-key-32-characters"),
        )
        .expect("keys");
        let user = Uuid::from_u128(42);
        let event = Uuid::from_u128(43);
        let at = Utc::now();
        let value = cursor(user, at, event, &keys);
        assert_eq!(decode_cursor(&value, user, &keys), Some((at, event)));
        assert_eq!(decode_cursor(&value, Uuid::from_u128(44), &keys), None);
        assert_eq!(decode_cursor(&(value.clone() + "A"), user, &keys), None);
        assert_eq!(
            decode_scoped_cursor(AUDIT_EVENTS, &value, user, &keys),
            None,
            "a security-events cursor does not page the audit"
        );
    }
}

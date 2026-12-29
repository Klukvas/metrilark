//! The ID token of the token endpoint. Its signature is not checked: the token
//! arrives straight from Google over a verified TLS connection, which OpenID
//! Connect Core 3.1.3.7 item 6 accepts in place of the signature. Every other
//! check of that section is made here. A token from any other source must
//! never be passed to this function.
use crate::EmailForms;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use subtle::ConstantTimeEq;

/// Google documents both spellings.
const ISSUERS: [&str; 2] = ["https://accounts.google.com", "accounts.google.com"];
/// The only domain whose addresses Google itself assigns, so that a verified
/// address proves the mailbox. Google Workspace domains (`hd`) prove only that
/// somebody controlled the domain once (ADR-0014).
const AUTHORITATIVE_DOMAIN: &str = "gmail.com";
const SUBJECT_MAX_BYTES: usize = 255;
const NAME_MAX_CHARS: usize = 100;
/// The token is seconds old when it is checked; the margins allow for clocks.
const ISSUED_BEFORE_MINUTES: i64 = 10;
const ISSUED_AFTER_SECONDS: i64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("google_id_token_invalid")]
pub struct ClaimsError;

/// Google's stable account identifier. It is personal data: never logged and
/// never returned.
#[derive(Clone)]
pub struct GoogleSubject(SecretString);
impl GoogleSubject {
    pub fn parse(value: &str) -> Result<Self, ClaimsError> {
        let shaped = !value.is_empty()
            && value.len() <= SUBJECT_MAX_BYTES
            && value.bytes().all(|byte| byte.is_ascii_graphic());
        shaped.then(|| Self(value.into())).ok_or(ClaimsError)
    }
    pub fn expose(&self) -> &str {
        self.0.expose_secret()
    }
}
impl std::fmt::Debug for GoogleSubject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GoogleSubject([redacted])")
    }
}

#[derive(Clone)]
pub struct GoogleIdentity {
    pub subject: GoogleSubject,
    /// Present only when Google has verified it.
    pub verified_email: Option<EmailForms>,
    /// A display name fit for an account, for the first sign-in only.
    pub name: Option<String>,
}
impl std::fmt::Debug for GoogleIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GoogleIdentity([redacted])")
    }
}
impl GoogleIdentity {
    /// Whether the verified address proves the mailbox by itself.
    pub fn is_authoritative(email: &EmailForms) -> bool {
        email
            .canonical()
            .rsplit_once('@')
            .is_some_and(|(_, domain)| domain == AUTHORITATIVE_DOMAIN)
    }
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: Audience,
    azp: Option<String>,
    exp: i64,
    iat: i64,
    nonce: String,
    sub: String,
    email: Option<String>,
    email_verified: Option<bool>,
    name: Option<String>,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}
impl Audience {
    /// A second audience is one we do not trust, so only a sole one passes.
    fn is_only(&self, client_id: &str) -> bool {
        match self {
            Self::One(value) => value == client_id,
            Self::Many(values) => matches!(values.as_slice(), [value] if value == client_id),
        }
    }
}

pub fn verify_id_token(
    token: &str,
    client_id: &str,
    nonce: &SecretString,
    now: DateTime<Utc>,
) -> Result<GoogleIdentity, ClaimsError> {
    let claims = claims(token)?;
    let issued = DateTime::from_timestamp(claims.iat, 0).ok_or(ClaimsError)?;
    let expires = DateTime::from_timestamp(claims.exp, 0).ok_or(ClaimsError)?;
    let genuine = ISSUERS.contains(&claims.iss.as_str())
        && claims.aud.is_only(client_id)
        && claims.azp.as_deref().is_none_or(|azp| azp == client_id)
        && expires > now
        && issued > now - Duration::minutes(ISSUED_BEFORE_MINUTES)
        && issued <= now + Duration::seconds(ISSUED_AFTER_SECONDS)
        && bool::from(
            claims
                .nonce
                .as_bytes()
                .ct_eq(nonce.expose_secret().as_bytes()),
        );
    if !genuine {
        return Err(ClaimsError);
    }
    Ok(GoogleIdentity {
        subject: GoogleSubject::parse(&claims.sub)?,
        verified_email: claims
            .email
            .filter(|_| claims.email_verified == Some(true))
            .and_then(|email| EmailForms::parse(&email).ok()),
        name: claims.name.as_deref().and_then(display_name),
    })
}

fn claims(token: &str) -> Result<Claims, ClaimsError> {
    let mut parts = token.split('.');
    let (Some(_), Some(payload), Some(_), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ClaimsError);
    };
    let payload = URL_SAFE_NO_PAD.decode(payload).map_err(|_| ClaimsError)?;
    // The cause could quote a claim, so it is dropped here on purpose.
    serde_json::from_slice(&payload).map_err(|_| ClaimsError)
}

/// The account rules of a name (ADR-0003); a name outside them is left out
/// rather than cut.
fn display_name(value: &str) -> Option<String> {
    let value = value.trim();
    let shaped = !value.is_empty()
        && value.chars().count() <= NAME_MAX_CHARS
        && !value.chars().any(char::is_control);
    shaped.then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const CLIENT: &str = "1234-abc.apps.googleusercontent.com";
    const NOW: i64 = 1_800_000_000;

    fn valid() -> Value {
        json!({
            "iss": "https://accounts.google.com", "aud": CLIENT, "azp": CLIENT,
            "exp": NOW + 3600, "iat": NOW - 1, "nonce": "nonce-value", "sub": "10987654321",
            "email": "Person@Gmail.com", "email_verified": true, "name": " Person Name ",
            "hd": "ignored.example",
        })
    }
    fn check(claims: &Value) -> Result<GoogleIdentity, ClaimsError> {
        let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
        let now = DateTime::from_timestamp(NOW, 0).expect("time");
        verify_id_token(
            &format!("e30.{payload}.sig"),
            CLIENT,
            &"nonce-value".into(),
            now,
        )
    }
    fn with(key: &str, value: Value) -> Value {
        let mut claims = valid();
        claims[key] = value;
        claims
    }
    fn without(key: &str) -> Value {
        let mut claims = valid();
        claims.as_object_mut().expect("object").remove(key);
        claims
    }

    #[test]
    fn a_valid_token_gives_the_identity() {
        let identity = check(&valid()).expect("valid");
        assert_eq!(identity.subject.expose(), "10987654321");
        let email = identity.verified_email.expect("verified");
        assert_eq!(email.canonical(), "person@gmail.com");
        assert!(GoogleIdentity::is_authoritative(&email));
        assert_eq!(identity.name.as_deref(), Some("Person Name"));
        for accepted in [
            with("iss", json!("accounts.google.com")),
            with("aud", json!([CLIENT])),
            without("azp"),
            without("name"),
        ] {
            assert!(check(&accepted).is_ok());
        }
    }

    #[test]
    fn every_failed_claim_check_refuses_the_token() {
        for refused in [
            with("iss", json!("https://accounts.google.com.evil.example")),
            with("iss", json!("http://accounts.google.com")),
            with("aud", json!("other.apps.googleusercontent.com")),
            with("aud", json!([CLIENT, "other"])),
            with("aud", json!([])),
            with("azp", json!("other.apps.googleusercontent.com")),
            with("exp", json!(NOW)),
            with("exp", json!(i64::MAX)),
            with("iat", json!(NOW - ISSUED_BEFORE_MINUTES * 60)),
            with("iat", json!(NOW + ISSUED_AFTER_SECONDS + 1)),
            with("nonce", json!("nonce-valuf")),
            with("nonce", json!("")),
            with("sub", json!("")),
            with("sub", json!("a b")),
            with("sub", json!("x".repeat(256))),
            without("iss"),
            without("aud"),
            without("exp"),
            without("iat"),
            without("nonce"),
            without("sub"),
        ] {
            assert!(check(&refused).is_err(), "{refused}");
        }
        let now = DateTime::from_timestamp(NOW, 0).expect("time");
        for broken in ["", "a.b", "a.b.c.d", "e30.e30.sig", "e30.!!.sig"] {
            assert!(verify_id_token(broken, CLIENT, &"nonce-value".into(), now).is_err());
        }
    }

    #[test]
    fn an_unverified_or_unusable_address_is_absent_not_fatal() {
        for claims in [
            with("email_verified", json!(false)),
            without("email_verified"),
            without("email"),
            with("email", json!("not an address")),
        ] {
            assert!(check(&claims).expect("token").verified_email.is_none());
        }
        assert!(check(&with("email_verified", json!("true"))).is_err());
    }

    #[test]
    fn only_gmail_addresses_are_authoritative() {
        for (address, expected) in [
            ("a@gmail.com", true),
            ("a@GMAIL.com", true),
            ("a@googlemail.com", false),
            ("a@sub.gmail.com", false),
            ("a@gmail.com.example", false),
            ("a@notgmail.com", false),
            ("a@workspace.example", false),
        ] {
            let email = EmailForms::parse(address).expect("address");
            assert_eq!(
                GoogleIdentity::is_authoritative(&email),
                expected,
                "{address}"
            );
        }
    }

    #[test]
    fn an_unfit_name_is_left_out() {
        for name in ["", "   ", "a\u{7}b", &"x".repeat(101)] {
            let identity = check(&with("name", json!(name))).expect("token");
            assert_eq!(identity.name, None);
        }
        let longest = "я".repeat(100);
        let identity = check(&with("name", json!(longest))).expect("token");
        assert_eq!(identity.name, Some(longest));
    }

    #[test]
    fn nothing_of_an_identity_is_printed() {
        let identity = check(&valid()).expect("valid");
        assert_eq!(format!("{identity:?}"), "GoogleIdentity([redacted])");
        assert_eq!(
            format!("{:?}", identity.subject),
            "GoogleSubject([redacted])"
        );
    }
}

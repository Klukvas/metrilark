//! One sign-in flow, kept in the browser as a sealed cookie. The server stores
//! nothing: `state`, `nonce` and the PKCE verifier are derived from the
//! cookie's random seed with a server key, so neither the cookie nor the
//! authorization address alone completes a flow.
use crate::{SessionDigest, SessionKeys, TokenError, keys::mac};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use rand::{RngCore, rngs::OsRng};
use secrecy::SecretString;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub const FLOW_LIFETIME_SECONDS: i64 = 600;
/// Another API instance may have started the flow with a slightly faster clock.
const CLOCK_SKEW_SECONDS: i64 = 60;
const VERSION: u8 = 1;
/// version, intent, start time, seed, session binding; the return path follows.
const HEADER: usize = 1 + 1 + 8 + 32 + 32;
const NO_SESSION: [u8; 32] = [0; 32];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    SignIn,
    Link,
    StepUp,
}
impl Intent {
    fn code(self) -> u8 {
        match self {
            Self::SignIn => 1,
            Self::Link => 2,
            Self::StepUp => 3,
        }
    }
    fn from_code(code: u8) -> Option<Self> {
        [Self::SignIn, Self::Link, Self::StepUp]
            .into_iter()
            .find(|intent| intent.code() == code)
    }
}

#[derive(Debug)]
pub struct FlowRequest<'a> {
    pub intent: Intent,
    /// The session a link or a step-up belongs to; `None` for a sign-in.
    pub session: Option<&'a SessionDigest>,
    pub return_to: &'a str,
}

/// What the start of a flow hands out. `cookie` stays with the browser, the
/// rest goes into the authorization address.
pub struct StartedFlow {
    pub cookie: SecretString,
    pub state: SecretString,
    pub nonce: SecretString,
    pub challenge: String,
}
/// A flow whose cookie and `state` agree and are fresh.
pub struct ReturnedFlow {
    pub intent: Intent,
    pub return_to: String,
    pub nonce: SecretString,
    pub verifier: SecretString,
    binding: [u8; 32],
    key: [u8; 32],
}
impl std::fmt::Debug for StartedFlow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StartedFlow([redacted])")
    }
}
impl std::fmt::Debug for ReturnedFlow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReturnedFlow([redacted])")
    }
}
impl ReturnedFlow {
    /// Whether `session` is the one the link or step-up was started from.
    pub fn is_bound_to(&self, session: &SessionDigest) -> bool {
        binding(&self.key, Some(session))
            .ct_eq(&self.binding)
            .into()
    }
}

impl SessionKeys {
    pub fn start_google_flow(
        &self,
        request: &FlowRequest<'_>,
        now: DateTime<Utc>,
    ) -> Result<StartedFlow, TokenError> {
        let key = self.google_flow();
        let mut seed = [0; 32];
        OsRng.try_fill_bytes(&mut seed).map_err(|_| TokenError)?;
        let mut payload = vec![VERSION, request.intent.code()];
        payload.extend_from_slice(&now.timestamp().to_be_bytes());
        payload.extend_from_slice(&seed);
        payload.extend_from_slice(&binding(key, request.session));
        payload.extend_from_slice(request.return_to.as_bytes());
        let verifier = derived(key, b"verifier", &seed);
        Ok(StartedFlow {
            cookie: format!(
                "{}.{}",
                URL_SAFE_NO_PAD.encode(&payload),
                URL_SAFE_NO_PAD.encode(seal(key, &payload))
            )
            .into(),
            state: derived(key, b"state", &seed).into(),
            nonce: derived(key, b"nonce", &seed).into(),
            challenge: URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
        })
    }
    /// `None` for every reason alike: forged, expired, or another flow's `state`.
    pub fn return_google_flow(
        &self,
        cookie: &str,
        state: &str,
        now: DateTime<Utc>,
    ) -> Option<ReturnedFlow> {
        let (payload, tag) = cookie.split_once('.')?;
        let payload = decode(payload)?;
        let tag = decode(tag)?;
        let key = self
            .google_flow_accepted(now)
            .find(|key| bool::from(seal(key, &payload).ct_eq(tag.as_slice())))?;
        let (header, return_to) = payload.split_at_checked(HEADER)?;
        let started = i64::from_be_bytes(header[2..10].try_into().ok()?);
        let age = now.signed_duration_since(DateTime::from_timestamp(started, 0)?);
        let fresh = age >= Duration::seconds(-CLOCK_SKEW_SECONDS)
            && age < Duration::seconds(FLOW_LIFETIME_SECONDS);
        let seed = &header[10..42];
        let expected = derived(key, b"state", seed);
        if header[0] != VERSION
            || !fresh
            || !bool::from(expected.as_bytes().ct_eq(state.as_bytes()))
        {
            return None;
        }
        Some(ReturnedFlow {
            intent: Intent::from_code(header[1])?,
            return_to: String::from_utf8(return_to.to_vec()).ok()?,
            nonce: derived(key, b"nonce", seed).into(),
            verifier: derived(key, b"verifier", seed).into(),
            binding: header[42..HEADER].try_into().ok()?,
            key: *key,
        })
    }
}

/// Refuses a second spelling of the same bytes.
fn decode(value: &str) -> Option<Vec<u8>> {
    let bytes = URL_SAFE_NO_PAD.decode(value).ok()?;
    (URL_SAFE_NO_PAD.encode(&bytes) == value).then_some(bytes)
}
fn seal(key: &[u8; 32], payload: &[u8]) -> [u8; 32] {
    labelled(key, b"seal", payload)
}
fn derived(key: &[u8; 32], label: &[u8], seed: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(labelled(key, label, seed))
}
/// The cookie carries this value, never the stored digest of the session.
fn binding(key: &[u8; 32], session: Option<&SessionDigest>) -> [u8; 32] {
    session.map_or(NO_SESSION, |digest| {
        labelled(key, b"session", digest.as_bytes())
    })
}
fn labelled(key: &[u8; 32], label: &[u8], value: &[u8]) -> [u8; 32] {
    let mut message = label.to_vec();
    message.push(0);
    message.extend_from_slice(value);
    mac(key, &message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PreviousMasterKey;
    use secrecy::ExposeSecret;

    fn keys(master: &str, previous: Option<PreviousMasterKey>) -> SessionKeys {
        let kid = if previous.is_some() { 2 } else { 1 };
        SessionKeys::new(
            kid,
            master.repeat(32).into(),
            previous,
            "s".repeat(32).into(),
        )
        .expect("keys")
    }
    fn at() -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).expect("time")
    }
    fn start(keys: &SessionKeys, session: Option<&SessionDigest>, intent: Intent) -> StartedFlow {
        let request = FlowRequest {
            intent,
            session,
            return_to: "/projects?tab=a",
        };
        keys.start_google_flow(&request, at()).expect("rng")
    }
    fn finish(keys: &SessionKeys, flow: &StartedFlow, now: DateTime<Utc>) -> Option<ReturnedFlow> {
        keys.return_google_flow(flow.cookie.expose_secret(), flow.state.expose_secret(), now)
    }

    #[test]
    fn a_flow_returns_what_it_was_started_with() {
        let keys = keys("a", None);
        let session = SessionDigest::from_bytes([7; 32]);
        let flow = start(&keys, Some(&session), Intent::Link);
        let back = finish(&keys, &flow, at()).expect("fresh flow");
        assert_eq!(back.intent, Intent::Link);
        assert_eq!(back.return_to, "/projects?tab=a");
        assert_eq!(back.nonce.expose_secret(), flow.nonce.expose_secret());
        assert!(back.is_bound_to(&session));
        assert!(!back.is_bound_to(&SessionDigest::from_bytes([8; 32])));
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(back.verifier.expose_secret()));
        assert_eq!(challenge, flow.challenge);
        // RFC 7636 §4.1: at least 43 characters.
        assert_eq!(back.verifier.expose_secret().len(), 43);
    }

    #[test]
    fn a_sign_in_is_bound_to_no_session() {
        let keys = keys("a", None);
        let flow = start(&keys, None, Intent::SignIn);
        let back = finish(&keys, &flow, at()).expect("fresh flow");
        assert!(!back.is_bound_to(&SessionDigest::from_bytes([0; 32])));
    }

    #[test]
    fn a_flow_ends_after_ten_minutes_and_never_starts_in_the_far_future() {
        let keys = keys("a", None);
        let flow = start(&keys, None, Intent::SignIn);
        let end = at() + Duration::seconds(FLOW_LIFETIME_SECONDS);
        assert!(finish(&keys, &flow, end - Duration::seconds(1)).is_some());
        assert!(finish(&keys, &flow, end).is_none());
        let skew = Duration::seconds(CLOCK_SKEW_SECONDS);
        assert!(finish(&keys, &flow, at() - skew).is_some());
        assert!(finish(&keys, &flow, at() - skew - Duration::seconds(1)).is_none());
    }

    #[test]
    fn a_changed_cookie_or_a_foreign_state_is_refused() {
        let keys = keys("a", None);
        let mine = start(&keys, None, Intent::SignIn);
        let other = start(&keys, None, Intent::SignIn);
        let cookie = mine.cookie.expose_secret();
        assert!(
            keys.return_google_flow(cookie, other.state.expose_secret(), at())
                .is_none()
        );
        let state = mine.state.expose_secret();
        for index in 0..cookie.len() {
            let mut bytes = cookie.as_bytes().to_vec();
            bytes[index] = if bytes[index] == b'A' { b'B' } else { b'A' };
            let changed = String::from_utf8(bytes).expect("ascii");
            assert!(
                keys.return_google_flow(&changed, state, at()).is_none(),
                "byte {index}"
            );
        }
        for broken in [
            "",
            ".",
            "a.b",
            &cookie[..cookie.len() - 1],
            &format!("{cookie}="),
        ] {
            assert!(keys.return_google_flow(broken, state, at()).is_none());
        }
        assert!(keys.return_google_flow(cookie, "", at()).is_none());
    }

    #[test]
    fn a_flow_survives_a_master_key_rotation_for_a_day() {
        let old = keys("a", None);
        let rotated = |rotated_at| {
            keys(
                "b",
                Some(PreviousMasterKey {
                    kid: 1,
                    secret: "a".repeat(32).into(),
                    rotated_at,
                }),
            )
        };
        let flow = start(&old, None, Intent::StepUp);
        let now = at() + Duration::seconds(30);
        assert!(finish(&rotated(at()), &flow, now).is_some());
        assert!(finish(&rotated(now - Duration::hours(24)), &flow, now).is_none());
        assert!(finish(&keys("b", None), &flow, now).is_none());
    }

    #[test]
    fn nothing_of_a_flow_is_printed() {
        let keys = keys("a", None);
        let flow = start(&keys, None, Intent::SignIn);
        let back = finish(&keys, &flow, at()).expect("fresh flow");
        assert_eq!(format!("{flow:?}"), "StartedFlow([redacted])");
        assert_eq!(format!("{back:?}"), "ReturnedFlow([redacted])");
    }
}

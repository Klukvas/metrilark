//! The two addresses of Google this process knows, and the one request it makes.
//! No answer of Google is logged, quoted or kept.
use axum::http::StatusCode;
use metrilark_core::{config::GoogleSettings, deploy::DeployEnv};
use metrilark_identity::google::{Intent, ReturnedFlow, StartedFlow};
use metrilark_identity::{ExposeSecret, SecretString};
use serde::Deserialize;
use std::{sync::Arc, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use ureq::tls::{TlsConfig, TlsProvider};
use url::Url;

const AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// The panel page Google returns the browser to; it posts the answer to us.
const CALLBACK_PATH: &str = "/auth/google/callback";
const SCOPE: &str = "openid email profile";
/// The whole exchange: name lookup, TLS, request and answer.
const TIMEOUT: Duration = Duration::from_secs(5);
const ANSWER_MAX_BYTES: u64 = 65_536;
/// Exchanges block a thread each, so a slow Google may hold only this many.
const SLOTS: usize = 4;

/// Why Google gave no identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExchangeError {
    /// The code is wrong, spent or not ours.
    Refused,
    /// No usable answer, including one about our own registration.
    Unavailable,
}

#[derive(Clone)]
pub struct GoogleClient {
    client_id: String,
    secret: SecretString,
    redirect_uri: String,
    authorize_url: Url,
    token_url: String,
    agent: ureq::Agent,
    slots: Arc<Semaphore>,
}
impl std::fmt::Debug for GoogleClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GoogleClient([redacted])")
    }
}

/// The right to make one exchange.
#[derive(Debug)]
pub struct Slot {
    _permit: OwnedSemaphorePermit,
}

impl GoogleClient {
    /// `None` when the sign-in is off: nothing is built and nothing connects.
    pub fn from_settings(
        settings: &GoogleSettings,
        origin: &str,
        env: Option<DeployEnv>,
    ) -> Result<Option<Self>, &'static str> {
        if !settings.is_enabled() {
            return Ok(None);
        }
        let secret = settings.resolve_secret(env)?;
        #[cfg(feature = "fake-providers")]
        if let Some(base) = &settings.fake_url {
            return Self::at_fake(&settings.client_id, secret, origin, base).map(Some);
        }
        Self::at(
            &settings.client_id,
            secret,
            origin,
            AUTHORIZE_URL,
            TOKEN_URL,
        )
        .map(Some)
    }

    /// A loopback stand-in, never a part of a release build.
    #[cfg(any(test, feature = "fake-providers"))]
    pub fn at_fake(
        client_id: &str,
        secret: SecretString,
        origin: &str,
        base: &str,
    ) -> Result<Self, &'static str> {
        let (authorize, token) = (format!("{base}/authorize"), format!("{base}/token"));
        Self::at(client_id, secret, origin, &authorize, &token)
    }

    fn at(
        client_id: &str,
        secret: SecretString,
        origin: &str,
        authorize_url: &str,
        token_url: &str,
    ) -> Result<Self, &'static str> {
        let tls = TlsConfig::builder().provider(TlsProvider::Rustls).build();
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .max_redirects(0)
            .http_status_as_error(false)
            .proxy(None)
            .tls_config(tls)
            .build();
        Ok(Self {
            client_id: client_id.to_owned(),
            secret,
            redirect_uri: format!("{origin}{CALLBACK_PATH}"),
            authorize_url: Url::parse(authorize_url).map_err(|_| "auth.google")?,
            token_url: token_url.to_owned(),
            agent: agent.into(),
            slots: Arc::new(Semaphore::new(SLOTS)),
        })
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// Where the browser goes to sign in. A link and a step-up ask which
    /// Google account is meant instead of taking the current one.
    pub fn authorization_url(&self, flow: &StartedFlow, intent: Intent) -> String {
        let mut url = self.authorize_url.clone();
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", &self.redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", SCOPE)
            .append_pair("state", flow.state.expose_secret())
            .append_pair("nonce", flow.nonce.expose_secret())
            .append_pair("code_challenge", &flow.challenge)
            .append_pair("code_challenge_method", "S256");
        if intent != Intent::SignIn {
            pairs.append_pair("prompt", "select_account");
        }
        drop(pairs);
        url.into()
    }

    /// `None` when all are taken: the caller answers at once, never waits.
    pub fn slot(&self) -> Option<Slot> {
        let _permit = self.slots.clone().try_acquire_owned().ok()?;
        Some(Slot { _permit })
    }

    /// Trades the code for the ID token; the other tokens are never read.
    /// The slot stays taken until the request ends, even if the caller is gone.
    pub async fn exchange(
        &self,
        code: SecretString,
        flow: &ReturnedFlow,
        slot: Slot,
    ) -> Result<SecretString, ExchangeError> {
        let client = self.clone();
        let verifier = flow.verifier.clone();
        let answer = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            client.exchange_blocking(&code, &verifier)
        })
        .await;
        // Logged here, inside the request's span, not on the blocking thread.
        answer.unwrap_or(Err(Failure::NoAnswer)).map_err(|failure| {
            failure.log();
            match failure {
                Failure::Refused => ExchangeError::Refused,
                Failure::ClientRejected | Failure::NoAnswer => ExchangeError::Unavailable,
            }
        })
    }

    fn exchange_blocking(
        &self,
        code: &SecretString,
        verifier: &SecretString,
    ) -> Result<SecretString, Failure> {
        let form = [
            ("grant_type", "authorization_code"),
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.secret.expose_secret()),
            ("redirect_uri", self.redirect_uri.as_str()),
            ("code", code.expose_secret()),
            ("code_verifier", verifier.expose_secret()),
        ];
        // The error could quote the request, so only its fact is reported.
        let mut answer = self
            .agent
            .post(&self.token_url)
            .send_form(form)
            .map_err(|_| Failure::NoAnswer)?;
        let status = answer.status();
        let body = answer
            .body_mut()
            .with_config()
            .limit(ANSWER_MAX_BYTES)
            .read_to_vec()
            .map_err(|_| Failure::NoAnswer)?;
        if status == StatusCode::OK {
            return serde_json::from_slice::<Tokens>(&body)
                .map(|tokens| tokens.id_token)
                .map_err(|_| Failure::NoAnswer);
        }
        Err(Failure::from_answer(status, &body))
    }
}

#[derive(Deserialize)]
struct Tokens {
    id_token: SecretString,
}
#[derive(Deserialize)]
struct Refusal {
    error: String,
}

/// What an operator has to tell apart.
#[derive(Debug, Clone, Copy)]
enum Failure {
    Refused,
    /// Our own registration is wrong: nobody can sign in until it is corrected.
    ClientRejected,
    NoAnswer,
}
impl Failure {
    fn from_answer(status: StatusCode, body: &[u8]) -> Self {
        let error = serde_json::from_slice::<Refusal>(body)
            .map(|refusal| refusal.error)
            .unwrap_or_default();
        match error.as_str() {
            "invalid_grant" if status == StatusCode::BAD_REQUEST => Self::Refused,
            "invalid_client" | "unauthorized_client" | "redirect_uri_mismatch" => {
                Self::ClientRejected
            }
            _ => Self::NoAnswer,
        }
    }
    fn log(self) {
        match self {
            Self::Refused => {}
            Self::ClientRejected => {
                tracing::error!(target: "metrilark_api::auth", code = "google_client_rejected", "google sign-in client rejected");
            }
            Self::NoAnswer => {
                tracing::warn!(target: "metrilark_api::auth", code = "google_exchange_unavailable", "google sign-in exchange failed");
            }
        }
    }
}

#[cfg(test)]
mod tests;

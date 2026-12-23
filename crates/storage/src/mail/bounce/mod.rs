//! Pull hard bounces and complaints without holding a database connection
//! during provider I/O. Only HMACs, opaque positions and fixed error codes
//! cross the storage boundary.
#[cfg(feature = "fake-providers")]
pub mod fake;
mod store;

use chrono::{DateTime, Utc};
use metrilark_identity::{EmailForms, SessionKeys};
use secrecy::{ExposeSecret, SecretString};
use std::{collections::BTreeMap, fmt, sync::Arc, time::Duration};
use store::Store;

const LIMIT: usize = 1_000;
const STALE_AFTER: chrono::Duration = chrono::Duration::hours(2);
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    HardBounce,
    Complaint,
}
impl Reason {
    fn code(self) -> &'static str {
        match self {
            Self::HardBounce => "hard_bounce",
            Self::Complaint => "complaint",
        }
    }
}

/// No error payload: URLs, response bodies and provider tokens stay private.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedError {
    Unavailable,
    InvalidPage,
    Timeout,
}
impl FeedError {
    fn code(self) -> &'static str {
        match self {
            Self::Unavailable => "provider_unavailable",
            Self::InvalidPage => "invalid_page",
            Self::Timeout => "timeout",
        }
    }
}

/// The position immediately AFTER the delivered events, never after any
/// unconsumed tail. An adapter must request at most sink.remaining() events.
#[derive(Debug)]
pub struct PageEnd {
    pub next: SecretString,
    pub more: bool,
}

pub trait Provider: Send + Sync {
    fn name(&self) -> &'static str;
    fn page(
        &self,
        read_key: &SecretString,
        cursor: &SecretString,
        sink: &mut Sink<'_>,
    ) -> impl Future<Output = Result<PageEnd, FeedError>> + Send;
}

struct Batch {
    next: SecretString,
    writes: BTreeMap<[u8; 32], Reason>,
    seen: usize,
    burst: bool,
}

/// An adapter passes each address here as it decodes the event. No raw
/// recipient or response body is held in the batch or returned to the worker.
pub struct Sink<'a> {
    keys: &'a SessionKeys,
    batch: &'a mut Batch,
}
impl fmt::Debug for Sink<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sink").finish_non_exhaustive()
    }
}
impl Sink<'_> {
    pub fn remaining(&self) -> usize {
        LIMIT - self.batch.seen
    }

    pub fn push(&mut self, recipient: &str, reason: Reason) -> Result<(), FeedError> {
        if self.remaining() == 0 {
            return Err(FeedError::InvalidPage);
        }
        let forms = EmailForms::parse(recipient).map_err(|_| FeedError::InvalidPage)?;
        self.batch
            .writes
            .insert(self.keys.suppression_mac(forms.limit()), reason);
        // Replayed or equivalent addresses still count towards the fuse.
        self.batch.seen += 1;
        Ok(())
    }
}

async fn collect(
    keys: &SessionKeys,
    provider: &impl Provider,
    key: &SecretString,
    start: &SecretString,
) -> Result<Batch, FeedError> {
    let mut batch = Batch {
        next: start.clone(),
        writes: BTreeMap::new(),
        seen: 0,
        burst: false,
    };
    loop {
        let before = batch.seen;
        let pos = batch.next.clone();
        let end = provider
            .page(
                key,
                &pos,
                &mut Sink {
                    keys,
                    batch: &mut batch,
                },
            )
            .await?;
        if (end.more && before == batch.seen)
            || (before != batch.seen
                && (end.next.expose_secret().is_empty()
                    || end.next.expose_secret() == pos.expose_secret()
                    || end.next.expose_secret() == start.expose_secret()))
        {
            return Err(FeedError::InvalidPage);
        }
        batch.next = end.next;
        if !end.more || batch.seen == LIMIT {
            batch.burst = end.more;
            return Ok(batch);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollError {
    Credentials,
    Storage,
    Feed(FeedError),
}

pub struct Worker {
    pool: sqlx::PgPool,
    gate: Arc<tokio::sync::Semaphore>,
    keys: Arc<SessionKeys>,
}
impl fmt::Debug for Worker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Worker").finish_non_exhaustive()
    }
}

impl super::PgMail {
    /// Share the bounded mail pool. The adapter never receives SMTP credentials.
    pub fn bounce_worker(&self) -> Worker {
        Worker {
            pool: self.pool.clone(),
            gate: self.gate.clone(),
            keys: self.keys.clone(),
        }
    }
}
impl Worker {
    pub async fn poll(
        &self,
        provider: &impl Provider,
        read_key: &SecretString,
    ) -> Result<(), PollError> {
        poll(self, &self.keys, provider, read_key).await
    }
}

/// Publish an explicit failure before the first tick and when O-3 has not
/// configured a provider. Zero is a sentinel for an unknown last success.
pub fn unavailable() {
    metrics::gauge!("email_bounce_poll_last_success_timestamp_seconds").set(0.0);
    metrics::gauge!("email_bounce_poll_stale").set(1.0);
}

fn observe(last: Option<DateTime<Utc>>, now: DateTime<Utc>) {
    let Some(last) = last else {
        unavailable();
        return;
    };
    metrics::gauge!("email_bounce_poll_last_success_timestamp_seconds")
        .set(last.timestamp() as f64);
    metrics::gauge!("email_bounce_poll_stale")
        .set(f64::from(now - last >= STALE_AFTER || last > now));
}

async fn poll(
    store: &impl Store,
    keys: &SessionKeys,
    provider: &impl Provider,
    key: &SecretString,
) -> Result<(), PollError> {
    if key.expose_secret().trim().is_empty() {
        unavailable();
        return Err(PollError::Credentials);
    }
    let name = provider.name();
    let old = store.load(name).await.map_err(|()| {
        unavailable();
        PollError::Storage
    })?;
    observe(old.polled_at, old.server_now);
    let response = tokio::time::timeout(FETCH_TIMEOUT, collect(keys, provider, key, &old.cursor))
        .await
        .unwrap_or(Err(FeedError::Timeout));
    let batch = match response {
        Ok(batch) => batch,
        Err(error) => {
            store
                .fail(name, &old, error)
                .await
                .map_err(|()| PollError::Storage)?;
            return Err(PollError::Feed(error));
        }
    };
    let burst = batch.burst;
    let at = store
        .commit(name, &old, batch)
        .await
        .map_err(|()| PollError::Storage)?;
    observe(Some(at), at);
    metrics::gauge!("email_bounce_burst").set(f64::from(burst));
    Ok(())
}

#[cfg(test)]
#[cfg(feature = "fake-providers")]
mod fake_providers;

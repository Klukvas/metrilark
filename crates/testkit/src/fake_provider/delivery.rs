//! Webhook delivery and the `/control/*` faults it obeys. The fault is
//! chosen when an event is queued, under one lock with the controls, and one
//! worker sends in queue order, so a test that sets a control and then makes
//! a change knows exactly what the receiver gets.
//!
//! - `delay {ms}` — wait before every send (0 turns it off);
//! - `repeat {times}` — send every event this many times (1 is normal);
//! - `drop {count}` — lose the next `count` events;
//! - `reorder {enabled}` — hold events; switching it off sends the held ones
//!   newest first;
//! - `unavailable {enabled}` — the provider API answers 503 (see `routes`).
//!
//! One attempt per send: a lost delivery is what reconciliation is for.

use super::ledger::Event;
use chrono::Utc;
use http_body_util::Full;
use hyper::body::Bytes;
use hyper::header::CONTENT_TYPE;
use hyper::{Request, Uri};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use metrilark_billing::fake::signature::{self, SIGNATURE_HEADER};
use secrecy::{ExposeSecret, SecretSlice};
use std::io::Write;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;

const SEND_TIMEOUT: Duration = Duration::from_secs(5);
const REPEAT_MAX: u32 = 10;
const DELAY_MAX_MS: u64 = 60_000;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Faults {
    delay_ms: u64,
    repeat: u32,
    drop: u32,
    reorder: bool,
    unavailable: bool,
}

/// A control request that is out of range: 422.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutOfRange;

enum Job {
    Send {
        event: Event,
        times: u32,
        delay: Duration,
    },
    Hold(Event),
    Release,
}

/// The queue side, shared by the request handlers.
#[derive(Debug, Clone)]
pub struct Outbox {
    faults: Arc<Mutex<Faults>>,
    jobs: mpsc::UnboundedSender<Job>,
}

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Send { .. } => "Send",
            Self::Hold(_) => "Hold",
            Self::Release => "Release",
        })
    }
}

impl Outbox {
    /// The outbox and its worker; spawn the worker on the runtime.
    pub fn start(webhook_url: Uri, signing_key: SecretSlice<u8>) -> (Self, Worker) {
        let (jobs, queue) = mpsc::unbounded_channel();
        let outbox = Self {
            faults: Arc::new(Mutex::new(Faults::default())),
            jobs,
        };
        let worker = Worker {
            queue,
            held: Vec::new(),
            webhook_url,
            signing_key,
            client: Client::builder(TokioExecutor::new()).build_http(),
        };
        (outbox, worker)
    }

    fn faults(&self) -> std::sync::MutexGuard<'_, Faults> {
        self.faults.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues the events of one change, in order.
    pub fn enqueue(&self, events: Vec<Event>) {
        let mut faults = self.faults();
        for event in events {
            if faults.drop > 0 {
                faults.drop -= 1;
                log_line("webhook_dropped", &event.id, None);
                continue;
            }
            let job = if faults.reorder {
                Job::Hold(event)
            } else {
                Job::Send {
                    event,
                    times: faults.repeat.max(1),
                    delay: Duration::from_millis(faults.delay_ms),
                }
            };
            // The worker lives as long as the runtime; a closed queue means
            // the process is stopping and the event is lost like a drop.
            let _ = self.jobs.send(job);
        }
    }

    pub fn is_unavailable(&self) -> bool {
        self.faults().unavailable
    }

    pub fn set_delay(&self, ms: u64) -> Result<(), OutOfRange> {
        if ms > DELAY_MAX_MS {
            return Err(OutOfRange);
        }
        self.faults().delay_ms = ms;
        Ok(())
    }

    pub fn set_repeat(&self, times: u32) -> Result<(), OutOfRange> {
        if !(1..=REPEAT_MAX).contains(&times) {
            return Err(OutOfRange);
        }
        self.faults().repeat = times;
        Ok(())
    }

    pub fn set_drop(&self, count: u32) {
        self.faults().drop = count;
    }

    pub fn set_reorder(&self, enabled: bool) {
        let mut faults = self.faults();
        let release = faults.reorder && !enabled;
        faults.reorder = enabled;
        if release {
            // Under the lock, so no event of a later change overtakes them.
            let _ = self.jobs.send(Job::Release);
        }
    }

    pub fn set_unavailable(&self, enabled: bool) {
        self.faults().unavailable = enabled;
    }
}

/// Sends queued events one by one, signed at the moment of sending.
pub struct Worker {
    queue: mpsc::UnboundedReceiver<Job>,
    held: Vec<Event>,
    webhook_url: Uri,
    signing_key: SecretSlice<u8>,
    client: Client<HttpConnector, Full<Bytes>>,
}

impl std::fmt::Debug for Worker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Worker")
            .field("webhook_url", &self.webhook_url)
            .field("held", &self.held.len())
            .finish_non_exhaustive()
    }
}

impl Worker {
    pub async fn run(mut self) {
        while let Some(job) = self.queue.recv().await {
            match job {
                Job::Send {
                    event,
                    times,
                    delay,
                } => {
                    for _ in 0..times {
                        self.send(&event, delay).await;
                    }
                }
                Job::Hold(event) => self.held.push(event),
                Job::Release => {
                    let held = std::mem::take(&mut self.held);
                    for event in held.into_iter().rev() {
                        self.send(&event, Duration::ZERO).await;
                    }
                }
            }
        }
    }

    async fn send(&self, event: &Event, delay: Duration) {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let body = event.body();
        let header = signature::sign(
            self.signing_key.expose_secret(),
            Utc::now().timestamp(),
            body.as_bytes(),
        );
        let request = Request::post(self.webhook_url.clone())
            .header(CONTENT_TYPE, "application/json")
            .header(SIGNATURE_HEADER, header)
            .body(Full::new(Bytes::from(body)));
        let status = match request {
            Ok(request) => {
                match tokio::time::timeout(SEND_TIMEOUT, self.client.request(request)).await {
                    Ok(Ok(response)) => Some(response.status().as_u16()),
                    Ok(Err(_)) | Err(_) => None,
                }
            }
            Err(_) => None,
        };
        let message = match status {
            Some(code) if (200..300).contains(&code) => "webhook_delivered",
            _ => "webhook_failed",
        };
        log_line(message, &event.id, status);
    }
}

/// One JSON line on stdout per delivery outcome; event ids and statuses
/// only, never a body or the key.
fn log_line(message: &str, event_id: &str, status: Option<u16>) {
    let line = serde_json::json!({ "message": message, "event_id": event_id, "status": status });
    // stdout gone means nobody reads the log; delivery itself is unaffected.
    let _ = writeln!(std::io::stdout().lock(), "{line}");
}

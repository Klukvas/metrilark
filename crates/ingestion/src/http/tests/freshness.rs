use super::{super::*, support::*};
use crate::SourceClass;
use axum::body::{Body, Bytes};
use chrono::Duration;
use http_body::{Body as HttpBody, Frame};
use std::{
    future::Future,
    pin::Pin,
    sync::atomic::{AtomicBool, Ordering},
    task::{Context, Poll},
};
use tokio::{sync::Notify, time::Sleep};

#[derive(Default)]
struct BodyProgress {
    started: Notify,
    completed: AtomicBool,
}
struct DelayedBody {
    timer: Pin<Box<Sleep>>,
    progress: Arc<BodyProgress>,
    chunk: Option<Bytes>,
}
impl HttpBody for DelayedBody {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        if self.chunk.is_none() {
            return Poll::Ready(None);
        }
        self.progress.started.notify_one();
        if self.timer.as_mut().poll(cx).is_pending() {
            return Poll::Pending;
        }
        self.progress.completed.store(true, Ordering::SeqCst);
        Poll::Ready(self.chunk.take().map(|chunk| Ok(Frame::data(chunk))))
    }
}
async fn delayed_request(
    h: &Harness,
    seconds: u64,
) -> (
    tokio::task::JoinHandle<(u16, axum::http::HeaderMap, serde_json::Value)>,
    Arc<BodyProgress>,
) {
    let progress = Arc::new(BodyProgress::default());
    let body = Body::new(DelayedBody {
        timer: Box::pin(tokio::time::sleep(std::time::Duration::from_secs(seconds))),
        progress: progress.clone(),
        chunk: Some(Bytes::from(event().to_string())),
    });
    let router = h.router.clone();
    let response =
        tokio::spawn(async move { call(&router, request(SourceClass::TrustedServer, body)).await });
    progress.started.notified().await;
    (response, progress)
}
async fn advance_clocks(h: &Harness, seconds: u64) {
    let elapsed = std::time::Duration::from_secs(seconds);
    let utc = h.control.now() + Duration::from_std(elapsed).expect("duration");
    h.control.set_now(utc);
    // Primary received_at must advance with ingestion, even when no write occurs.
    h.writer.journal.clocks.set_utc(utc);
    h.writer.journal.clocks.advance_monotonic(elapsed);
    tokio::time::advance(elapsed).await;
}

struct ClockJumpBody {
    update: Option<Box<dyn FnOnce() + Send>>,
}
impl HttpBody for ClockJumpBody {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        Poll::Ready(self.update.take().map(|update| {
            update();
            Ok(Frame::data(Bytes::from(event().to_string())))
        }))
    }
}
fn old_scope(age: i64) -> Resolved {
    Resolved {
        fetched_at: Instant::now() - std::time::Duration::from_secs(age as u64),
        fetched_at_utc: now() - Duration::seconds(age),
        ..resolved(SourceClass::TrustedServer)
    }
}
async fn jump(h: &Harness, seconds: i64) -> (u16, axum::http::HeaderMap, serde_json::Value) {
    let control = h.control.clone();
    let body = Body::new(ClockJumpBody {
        update: Some(Box::new(move || {
            control.set_now(now() + Duration::seconds(seconds))
        })),
    });
    call(&h.router, request(SourceClass::TrustedServer, body)).await
}
fn fresh_scope() -> Resolved {
    Resolved {
        fetched_at_utc: now() + Duration::seconds(10),
        ..resolved(SourceClass::TrustedServer)
    }
}
fn assert_empty(h: &Harness) {
    assert_eq!(h.writer.calls(), 0);
    let snapshot = h.writer.journal.snapshot();
    assert!(snapshot.records.is_empty());
    assert!(snapshot.keys.events.is_empty());
    assert!(snapshot.keys.businesses.is_empty());
}

#[tokio::test(start_paused = true)]
async fn age59_plus_seven_second_body_refreshes_primary_pause_without_journal() {
    let h = Harness::with(old_scope(59));
    let started = Instant::now();
    assert_eq!(
        started - h.resolved.fetched_at,
        std::time::Duration::from_secs(59)
    );
    assert_eq!(
        h.control.now() - h.resolved.fetched_at_utc,
        Duration::seconds(59)
    );
    assert!(h.resolved.ingest_paused_at.is_none());
    let (response, progress) = delayed_request(&h, 7).await;
    assert_eq!(h.control.lookups(), 1);
    assert_eq!(h.control.refreshes(), 0);
    advance_clocks(&h, 3).await;
    assert!(!response.is_finished());
    assert!(!progress.completed.load(Ordering::SeqCst));
    assert_eq!(h.control.refreshes(), 0);
    // Operator pause COMMIT happens while the original cached lookup reads the body.
    h.control.set_refresh(Lookup::Resolved(Resolved {
        ingest_paused_at: Some(h.control.now()),
        fetched_at: Instant::now(),
        fetched_at_utc: h.control.now(),
        ..h.resolved.clone()
    }));
    assert_eq!(h.control.lookups(), 1);
    assert_eq!(h.control.refreshes(), 0);
    advance_clocks(&h, 4).await;
    let (status, headers, body) = response.await.expect("request task");
    assert_eq!(status, 429);
    assert_eq!(headers["retry-after"], "300");
    assert_eq!(body["code"], "quota_exceeded");
    assert_eq!(body["scope"], "organization");
    assert_eq!(body.as_object().expect("error").len(), 3);
    assert!(progress.completed.load(Ordering::SeqCst));
    assert_eq!(h.control.lookups(), 2);
    assert_eq!(h.control.refreshes(), 1);
    assert_eq!(started.elapsed(), std::time::Duration::from_secs(7));
    assert_eq!(h.control.now(), now() + Duration::seconds(7));
    assert_eq!(h.writer.journal.clocks.utc(), h.control.now());
    assert_eq!(h.writer.journal.clocks.monotonic(), Instant::now());
    assert_empty(&h);
}

#[tokio::test(start_paused = true)]
async fn ten_second_body_hits_eight_second_timeout_without_refresh_or_journal() {
    let h = Harness::with(old_scope(59));
    let started = Instant::now();
    let (response, progress) = delayed_request(&h, 10).await;
    assert_eq!(h.control.lookups(), 1);
    advance_clocks(&h, 8).await;
    let (status, _, body) = response.await.expect("request task");
    assert_eq!(status, 408);
    assert_eq!(body["code"], "request_timeout");
    assert_eq!(started.elapsed(), BODY_TIMEOUT);
    assert!(!progress.completed.load(Ordering::SeqCst));
    assert_eq!(h.control.now(), now() + Duration::seconds(8));
    assert_eq!(h.writer.journal.clocks.utc(), h.control.now());
    assert_eq!(h.writer.journal.clocks.monotonic(), Instant::now());
    assert_eq!(h.control.lookups(), 1);
    assert_eq!(h.control.refreshes(), 0);
    assert_empty(&h);
}

#[tokio::test(start_paused = true)]
async fn fresh_after_body_does_not_refresh_even_if_primary_has_changed() {
    let h = Harness::with(old_scope(40));
    h.control.set_refresh(Lookup::Unknown);
    assert_eq!(jump(&h, 10).await.0, 202);
    assert_eq!(h.control.refreshes(), 0);
    assert_eq!(h.writer.calls(), 1);
    let inputs = h.writer.inputs.lock().expect("inputs");
    assert_eq!(
        inputs[0].context.cp_valid_until,
        now() + Duration::seconds(20)
    );
}

#[tokio::test(start_paused = true)]
async fn expired_backend_never_uses_positive_cache_when_primary_is_down_or_revoked() {
    for (primary, status, code) in [
        (Lookup::Unavailable, 503, "temporarily_unavailable"),
        (Lookup::Unknown, 401, "unauthorized"),
        (
            Lookup::Resolved(old_scope(59)),
            503,
            "temporarily_unavailable",
        ),
    ] {
        let h = Harness::with(old_scope(59));
        h.control.set_refresh(primary);
        let (actual, headers, body) = jump(&h, 10).await;
        assert_eq!(actual, status);
        assert_eq!(body["code"], code);
        if status == 503 {
            assert_eq!(headers["retry-after"], "5");
        }
        assert_eq!(h.control.refreshes(), 1);
        assert_empty(&h);
    }
}

#[tokio::test(start_paused = true)]
async fn refreshed_deletion_and_holds_keep410_before_pause() {
    for (project_state, organization_hold) in [
        (ProjectState::Deleted, false),
        (ProjectState::Hold, false),
        (ProjectState::Active, true),
    ] {
        let h = Harness::with(old_scope(59));
        h.control.set_refresh(Lookup::Resolved(Resolved {
            project_state,
            organization_hold,
            ingest_paused_at: Some(now()),
            ..fresh_scope()
        }));
        let (status, _, body) = jump(&h, 10).await;
        assert_eq!(status, 410);
        assert_eq!(body["code"], "project_unavailable");
        assert_empty(&h);
    }
}

#[tokio::test(start_paused = true)]
async fn primary_pause_lifted_before_refresh_accepts_new_snapshot() {
    let h = Harness::with(old_scope(59));
    h.control.set_refresh(Lookup::Resolved(Resolved {
        ingest_paused_at: Some(now()),
        ..fresh_scope()
    }));
    h.control.set_refresh(Lookup::Resolved(fresh_scope())); // operator resume COMMIT
    h.writer
        .journal
        .clocks
        .set_utc(now() + Duration::seconds(10));
    assert_eq!(jump(&h, 10).await.0, 202);
    assert_eq!(h.control.refreshes(), 1);
    assert_eq!(h.writer.journal.snapshot().records.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn primary_one_hour_ahead_expires_cp_evidence_even_when_ingestion_is_fresh() {
    let h = Harness::new(SourceClass::TrustedServer);
    h.writer.journal.clocks.set_utc(now() + Duration::hours(1));
    let (status, headers, body) = h.send(event()).await;
    assert_eq!(status, 503);
    // CacheCoverage is CP evidence, class 5 s (ADR-0002 §10); fixed jitter.
    assert_eq!(headers["retry-after"], "5");
    assert_eq!(body["code"], "temporarily_unavailable");
    assert_eq!(h.control.refreshes(), 0); // no CP I/O from inside writer locks
    assert_eq!(h.writer.calls(), 1);
    let snapshot = h.writer.journal.snapshot();
    assert!(snapshot.records.is_empty());
    assert!(snapshot.keys.events.is_empty());
    assert!(snapshot.keys.businesses.is_empty());
}

#[tokio::test(start_paused = true)]
async fn future_cp_send_times_and_exact60_fail_closed() {
    for scope in [
        old_scope(60),
        Resolved {
            fetched_at_utc: now() + Duration::microseconds(1),
            ..old_scope(0)
        },
        Resolved {
            fetched_at: Instant::now() + std::time::Duration::from_secs(1),
            ..old_scope(0)
        },
    ] {
        let h = Harness::with(scope);
        assert_eq!(h.send(event()).await.0, 503);
        assert_empty(&h);
    }
}

#[tokio::test(start_paused = true)]
async fn adapter_without_primary_refresh_cannot_reuse_its_cached_lookup() {
    struct Cached(Arc<fake::FakeControlPlane>);
    impl ControlPlane for Cached {
        async fn lookup(&self, credential: &Credential) -> Lookup {
            self.0.lookup(credential).await
        }
        fn now(&self) -> chrono::DateTime<chrono::Utc> {
            self.0.now()
        }
    }
    let mut h = Harness::with(old_scope(59));
    h.router = ingest_router(
        h.writer.clone(),
        Arc::new(Cached(h.control.clone())),
        ring(),
    )
    .expect("router");
    assert_eq!(jump(&h, 10).await.0, 503);
    assert_eq!(h.control.lookups(), 1);
    assert_empty(&h);
}

/// `Lookup::Expired` in the second phase (the record ran out during the body
/// read and the adapter could not read it again) is the channel's expiry
/// cause, as in the first phase; nothing reaches the writer. The `Unknown`
/// answer in the same place is 401: the second answer is what decides, not
/// the old record of the first phase.
#[tokio::test(start_paused = true)]
async fn an_expired_answer_after_the_body_is_the_channel_expiry_cause() {
    use super::recorder::CounterLog;
    for (source, reason) in [
        (SourceClass::TrustedServer, "backend_key_ttl_expired"),
        (SourceClass::PublicBrowser, "stale_if_error_public_id"),
    ] {
        for (second, status, expiry) in [(Lookup::Expired, 503, 1), (Lookup::Unknown, 401, 0)] {
            let log = CounterLog::default();
            let _local = metrics::set_default_local_recorder(&log);
            let h = Harness::with(Resolved {
                fetched_at: Instant::now() - std::time::Duration::from_secs(59),
                fetched_at_utc: now() - Duration::seconds(59),
                ..resolved(source)
            });
            h.control.set_refresh(second.clone());
            let control = h.control.clone();
            let body = Body::new(ClockJumpBody {
                update: Some(Box::new(move || {
                    control.set_now(now() + Duration::seconds(10));
                    control.set_lookup(second);
                })),
            });
            let (actual, _, _) = call(&h.router, request(source, body)).await;
            assert_eq!(actual, status, "{source:?}");
            let labels = [("status", "503"), ("reason", reason)];
            assert_eq!(
                log.total("ingest_responses_total", &labels),
                expiry,
                "{source:?}"
            );
            assert_empty(&h);
        }
    }
}

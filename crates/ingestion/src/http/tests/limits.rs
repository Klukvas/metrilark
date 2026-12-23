use super::{super::*, support::*};
use crate::{
    SourceClass,
    validation::{BODY_LIMIT, EVENT_LIMIT},
};
use axum::{
    body::{Body, Bytes},
    http::Request,
};
use http_body::{Body as HttpBody, Frame};
use serde_json::json;
use std::{
    collections::VecDeque,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

struct ScriptBody {
    chunks: VecDeque<Result<Bytes, std::io::Error>>,
    polls: Arc<AtomicUsize>,
    hang: bool,
}
impl HttpBody for ScriptBody {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        self.polls.fetch_add(1, Ordering::SeqCst);
        match self.chunks.pop_front() {
            Some(chunk) => Poll::Ready(Some(chunk.map(Frame::data))),
            None if self.hang => Poll::Pending,
            None => Poll::Ready(None),
        }
    }
}
pub(super) fn scripted(
    chunks: Vec<Result<Bytes, std::io::Error>>,
    hang: bool,
) -> (Body, Arc<AtomicUsize>) {
    let polls = Arc::new(AtomicUsize::new(0));
    (
        Body::new(ScriptBody {
            chunks: chunks.into(),
            polls: polls.clone(),
            hang,
        }),
        polls,
    )
}
#[tokio::test]
async fn raw_cap_stops_before_broken_tail_and_without_known_length() {
    let h = Harness::new(SourceClass::TrustedServer);
    let (body, polls) = scripted(
        vec![
            Ok(Bytes::from(vec![b' '; BODY_LIMIT])),
            Ok(Bytes::from_static(b"x")),
            Err(std::io::Error::other("private-marker")),
        ],
        false,
    );
    let (status, _, body) = call(&h.router, request(SourceClass::TrustedServer, body)).await;
    assert_eq!(status, 413);
    assert_eq!(body["code"], "payload_too_large");
    assert_eq!(polls.load(Ordering::SeqCst), 2);
    assert_eq!(h.writer.calls(), 0);
    let (body, _) = scripted(
        vec![
            Ok(Bytes::from_static(b"{")),
            Err(std::io::Error::other("private-marker")),
        ],
        false,
    );
    let (status, _, body) = call(&h.router, request(SourceClass::TrustedServer, body)).await;
    assert_eq!(status, 400);
    assert!(!body.to_string().contains("private-marker"));
}
#[tokio::test(start_paused = true)]
async fn body_timeout_is_whole_body_and_releases_reservation() {
    let budget = Arc::new(super::super::body_budget::BodyBudget::new(BODY_LIMIT));
    let (body, _) = scripted(vec![Ok(Bytes::from_static(b"{"))], true);
    let future = super::super::body::read(body, budget.clone(), uuid::Uuid::nil());
    tokio::pin!(future);
    tokio::select! { _=&mut future=>panic!("must read"), _=tokio::time::sleep(Duration::from_secs(7))=>{} }
    assert_eq!(budget.available_permits(), 0);
    tokio::time::advance(Duration::from_secs(1)).await;
    let response = match future.await {
        Ok(_) => panic!("timeout"),
        Err(error) => error.into_response(),
    };
    assert_eq!(response.status(), 408);
    assert_eq!(budget.available_permits(), BODY_LIMIT);
    assert_eq!(budget.organization_count(), 0);
    let h = Harness::new(SourceClass::TrustedServer);
    let (body, _) = scripted(vec![], true);
    let (status, _, body) = call(&h.router, request(SourceClass::TrustedServer, body)).await;
    assert_eq!(status, 408);
    assert_eq!(body["code"], "request_timeout");
    assert_eq!(h.writer.calls(), 0);
}
#[tokio::test]
async fn completed_bodies_keep64mib_budget_until_request_drops() {
    let budget = Arc::new(super::super::body_budget::BodyBudget::new(
        INFLIGHT_BODY_BYTES,
    ));
    let mut bodies = Vec::new();
    for index in 0..128 {
        bodies.push(
            super::super::body::read(
                Body::from("{}"),
                budget.clone(),
                uuid::Uuid::from_u128(index),
            )
            .await
            .expect("body"),
        );
    }
    assert_eq!(budget.available_permits(), 0);
    let (body, polls) = scripted(vec![Ok(Bytes::from_static(b"private-marker"))], false);
    let response = match super::super::body::read(body, budget.clone(), uuid::Uuid::nil()).await {
        Ok(_) => panic!("budget"),
        Err(error) => error.into_response(),
    };
    assert_eq!(response.status(), 503);
    assert_eq!(polls.load(Ordering::SeqCst), 0);
    drop(bodies);
    assert_eq!(budget.available_permits(), INFLIGHT_BODY_BYTES);
    assert_eq!(budget.organization_count(), 0);
}
#[tokio::test]
async fn media_encoding_and_browser_plain_paths_share_validation() {
    let browser = Harness::new(SourceClass::PublicBrowser);
    for content in ["text/plain;charset=UTF-8", "text/plain"] {
        let req = Request::builder()
            .method("POST")
            .uri(format!("{EVENTS_PATH}?pid={PUBLIC}&sdk=browser/1.0.0"))
            .header("content-type", content)
            .body(Body::from(event().to_string()))
            .expect("request");
        assert_eq!(call(&browser.router, req).await.0, 202);
    }
    for (source, content, encoding) in [
        (SourceClass::TrustedServer, "text/plain;charset=UTF-8", None),
        (SourceClass::PublicBrowser, "application/xml", None),
        (
            SourceClass::PublicBrowser,
            "application/json",
            Some("identity"),
        ),
    ] {
        let h = Harness::new(source);
        let mut req = request(source, event().to_string());
        req.headers_mut()
            .insert("content-type", content.parse().expect("header"));
        if let Some(encoding) = encoding {
            req.headers_mut()
                .insert("content-encoding", encoding.parse().expect("header"));
        }
        let (status, _, body) = call(&h.router, req).await;
        assert_eq!(status, 415);
        assert_eq!(body["code"], "unsupported_media_type");
        assert_eq!(h.writer.calls(), 0);
    }
}
#[tokio::test]
async fn duplicate_keys_batch101_and_raw_event_limits() {
    let h = Harness::new(SourceClass::TrustedServer);
    for raw in [
        format!("{{\"events\":[],\"events\":[{}]}}", event()),
        format!(
            "{{\"events\":[{}],\"batch_id\":\"a\",\"batch_id\":\"b\"}}",
            event()
        ),
        event().to_string().replacen(
            "\"schema_version\":1",
            "\"schema_version\":1,\"schema_version\":1",
            1,
        ),
        event().to_string().replacen(
            "\"schema_version\":1",
            "\"properties\":{\"plan\":1,\"plan\":2},\"schema_version\":1",
            1,
        ),
    ] {
        let (status, _, body) = call(&h.router, request(SourceClass::TrustedServer, raw)).await;
        assert_eq!(status, 400);
        assert_eq!(body["code"], "invalid_payload");
    }
    assert_eq!(h.send(json!({"events":vec![event();101]})).await.0, 413);
    let oversized = format!("{{\"padding\":\"{}\"}}", "x".repeat(EVENT_LIMIT));
    assert_eq!(
        call(
            &h.router,
            request(SourceClass::TrustedServer, oversized.clone())
        )
        .await
        .0,
        413
    );
    let mixed = format!("{{\"events\":[{oversized},{}]}}", event());
    let (status, _, body) = call(&h.router, request(SourceClass::TrustedServer, mixed)).await;
    assert_eq!(status, 202);
    assert_eq!(
        body["results"][0],
        json!({"index":0,"status":"rejected","code":"payload_too_large"})
    );
    assert_eq!(body["results"][1]["status"], "accepted");
}
#[tokio::test(start_paused = true)]
async fn stale_cache_and_key_expiry_during_body_read_fail_closed() {
    let h = Harness::new(SourceClass::TrustedServer);
    let scope = Resolved {
        fetched_at: Instant::now() - CACHE_TTL,
        ..h.resolved.clone()
    };
    h.update(scope);
    assert_eq!(h.send(event()).await.0, 503);
    assert_eq!(h.writer.calls(), 0);
    // A lookup itself must be bounded, even if an adapter forgets its deadline.
    struct Hung;
    impl ControlPlane for Hung {
        async fn lookup(&self, _: &Credential) -> Lookup {
            std::future::pending().await
        }
    }
    let router = ingest_router(h.writer.clone(), Arc::new(Hung), ring()).expect("router");
    assert_eq!(
        call(
            &router,
            request(SourceClass::TrustedServer, event().to_string())
        )
        .await
        .0,
        503
    );
}

struct PacedBody {
    timer: Pin<Box<tokio::time::Sleep>>,
    interval: Duration,
    remaining: usize,
    chunk: Bytes,
    emitted: Arc<AtomicUsize>,
}
impl HttpBody for PacedBody {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        use std::future::Future;
        if self.remaining == 0 {
            return Poll::Ready(None);
        }
        if self.timer.as_mut().poll(cx).is_pending() {
            return Poll::Pending;
        }
        self.remaining -= 1;
        self.emitted.fetch_add(1, Ordering::SeqCst);
        let next = Instant::now() + self.interval;
        self.timer.as_mut().reset(next);
        Poll::Ready(Some(Ok(Frame::data(self.chunk.clone()))))
    }
}
fn paced(interval: Duration, remaining: usize, chunk: Bytes) -> (Body, Arc<AtomicUsize>) {
    let emitted = Arc::new(AtomicUsize::new(0));
    (
        Body::new(PacedBody {
            timer: Box::pin(tokio::time::sleep(interval)),
            interval,
            remaining,
            chunk,
            emitted: emitted.clone(),
        }),
        emitted,
    )
}
#[tokio::test(start_paused = true)]
async fn trickle_chunks_do_not_reset_eight_second_deadline() {
    let h = Harness::new(SourceClass::TrustedServer);
    let (body, emitted) = paced(Duration::from_secs(3), 4, Bytes::from_static(b" "));
    let start = Instant::now();
    let (status, _, body) = call(&h.router, request(SourceClass::TrustedServer, body)).await;
    assert_eq!(status, 408);
    assert_eq!(body["code"], "request_timeout");
    assert_eq!(Instant::now() - start, Duration::from_secs(8));
    assert_eq!(emitted.load(Ordering::SeqCst), 2);
    assert_eq!(h.writer.calls(), 0);
}
#[tokio::test(start_paused = true)]
async fn backend_scope_is_refreshed_after_body_crosses_ttl() {
    let h = Harness::new(SourceClass::TrustedServer);
    h.update(Resolved {
        fetched_at: Instant::now() - Duration::from_secs(55),
        ..h.resolved.clone()
    });
    let (body, _) = paced(Duration::from_secs(6), 1, Bytes::from(event().to_string()));
    let request = call(&h.router, request(SourceClass::TrustedServer, body));
    let revoke = async {
        tokio::time::sleep(Duration::from_secs(3)).await;
        h.control.set_lookup(Lookup::Unknown);
    };
    let ((status, _, _), ()) = tokio::join!(request, revoke);
    assert_eq!(status, 401);
    assert_eq!(h.control.lookups(), 2);
    assert_eq!(h.writer.calls(), 0);
}

#[tokio::test(start_paused = true)]
async fn refreshed_environment_pause_prevents_parsing_and_journal_handoff() {
    let h = Harness::new(SourceClass::TrustedServer);
    h.update(Resolved {
        fetched_at: Instant::now() - Duration::from_secs(55),
        ..h.resolved.clone()
    });
    let (body, _) = paced(
        Duration::from_secs(6),
        1,
        Bytes::from_static(b"invalid JSON"),
    );
    let request = call(&h.router, request(SourceClass::TrustedServer, body));
    let pause = async {
        tokio::time::sleep(Duration::from_secs(3)).await;
        h.update(Resolved {
            ingest_paused_at: Some(now()),
            fetched_at: Instant::now(),
            ..h.resolved.clone()
        });
    };
    let ((status, headers, body), ()) = tokio::join!(request, pause);
    assert_eq!(status, 429);
    assert_eq!(headers["retry-after"], "300");
    assert_eq!(body["code"], "quota_exceeded");
    assert_eq!(h.control.lookups(), 2);
    assert_eq!(h.writer.calls(), 0);
    assert!(h.writer.journal.snapshot().records.is_empty());
}

#[tokio::test(start_paused = true)]
async fn body_completion_timestamp_precedes_parsing_and_journal_handoff() {
    let h = Harness::new(SourceClass::TrustedServer);
    let started = Instant::now();
    let (body, _) = paced(Duration::from_secs(6), 1, Bytes::from(event().to_string()));
    assert_eq!(
        call(&h.router, request(SourceClass::TrustedServer, body))
            .await
            .0,
        202
    );
    let inputs = h.writer.inputs.lock().expect("inputs");
    assert_eq!(inputs[0].body_completed, started + Duration::from_secs(6));
}

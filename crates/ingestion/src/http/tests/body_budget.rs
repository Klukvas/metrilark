//! Organization saturation starts at the real HTTP entry point.
use super::{super::*, limits::scripted, support::*};
use crate::{SourceClass, retry::FixedJitter};
use std::sync::atomic::Ordering;
use tokio::task::JoinHandle;
use uuid::Uuid;

async fn hold(
    h: &Harness,
    count: usize,
) -> Vec<JoinHandle<(u16, axum::http::HeaderMap, serde_json::Value)>> {
    let mut tasks = Vec::new();
    for _ in 0..count {
        let (body, polls) = scripted(vec![], true);
        let router = h.router.clone();
        let task =
            tokio::spawn(
                async move { call(&router, request(SourceClass::TrustedServer, body)).await },
            );
        while polls.load(Ordering::SeqCst) == 0 {
            if task.is_finished() {
                panic!("request exited before body polling: {:?}", task.await);
            }
            tokio::task::yield_now().await;
        }
        tasks.push(task);
    }
    tasks
}
#[tokio::test(start_paused = true)]
async fn organization_budget_refuses_before_polling_and_other_organizations_continue() {
    assert_eq!(super::super::body_budget::ORGANIZATION_BODIES, 25);
    for (jitter, retry) in [
        (FixedJitter::Lowest, "4"),
        (FixedJitter::Center, "5"),
        (FixedJitter::Highest, "6"),
    ] {
        let h = Harness::with_jitter(resolved(SourceClass::TrustedServer), jitter);
        let tasks = hold(&h, 25).await;
        let (body, polls) = scripted(vec![], true);
        let (status, headers, body) =
            call(&h.router, request(SourceClass::TrustedServer, body)).await;
        assert_eq!(status, 503);
        assert_eq!(headers["retry-after"], retry);
        assert_eq!(body["code"], "temporarily_unavailable");
        assert_eq!(polls.load(Ordering::SeqCst), 0);
        let mut other = h.resolved.clone();
        other.tenant.organization_id = Uuid::from_u128(9);
        h.update(other);
        assert_eq!(h.send(event()).await.0, 202);
        for task in tasks {
            task.abort();
            let _ = task.await;
        }
        assert_released(&h.bodies);
        h.update(h.resolved.clone());
        assert_eq!(h.send(event()).await.0, 202);
    }
}
#[tokio::test(start_paused = true)]
async fn body_timeout_releases_all_organization_slots_at_eight_seconds() {
    let h = Harness::new(SourceClass::TrustedServer);
    let tasks = hold(&h, 25).await;
    tokio::time::advance(BODY_TIMEOUT).await;
    for task in tasks {
        let (status, _, body) = task.await.expect("request");
        assert_eq!(status, 408);
        assert_eq!(body["code"], "request_timeout");
    }
    assert_released(&h.bodies);
    assert_eq!(h.send(event()).await.0, 202);
}

fn assert_released(budget: &super::super::body_budget::BodyBudget) {
    assert_eq!(budget.available_permits(), INFLIGHT_BODY_BYTES);
    assert_eq!(budget.organization_count(), 0);
}

#[tokio::test(start_paused = true)]
async fn cancellation_returns_all_bytes_and_removes_organization() {
    let budget = std::sync::Arc::new(super::super::body_budget::BodyBudget::new(
        INFLIGHT_BODY_BYTES,
    ));
    let (body, polls) = scripted(vec![], true);
    let task_budget = budget.clone();
    let task =
        tokio::spawn(async move { super::super::body::read(body, task_budget, Uuid::nil()).await });
    while polls.load(Ordering::SeqCst) == 0 {
        assert!(!task.is_finished(), "body reader exited before polling");
        tokio::task::yield_now().await;
    }
    assert_eq!(
        budget.available_permits(),
        INFLIGHT_BODY_BYTES - crate::validation::BODY_LIMIT
    );
    assert_eq!(budget.organization_count(), 1);
    task.abort();
    assert!(matches!(task.await, Err(error) if error.is_cancelled()));
    assert_released(&budget);
}

#[tokio::test]
async fn stream_error_returns_all_bytes_and_removes_organization() {
    let budget = std::sync::Arc::new(super::super::body_budget::BodyBudget::new(
        INFLIGHT_BODY_BYTES,
    ));
    let (body, _) = scripted(vec![Err(std::io::Error::other("stream failed"))], false);
    let error = match super::super::body::read(body, budget.clone(), Uuid::nil()).await {
        Ok(_) => panic!("stream error must fail"),
        Err(error) => error,
    };
    assert_eq!(error.into_response().status(), 400);
    assert_released(&budget);
}

#[tokio::test(start_paused = true)]
async fn timeout_returns_all_bytes_and_removes_organization() {
    let budget = std::sync::Arc::new(super::super::body_budget::BodyBudget::new(
        INFLIGHT_BODY_BYTES,
    ));
    let (body, _) = scripted(vec![], true);
    let started = tokio::time::Instant::now();
    let error = match super::super::body::read(body, budget.clone(), Uuid::nil()).await {
        Ok(_) => panic!("hanging body must time out"),
        Err(error) => error,
    };
    assert_eq!(error.into_response().status(), 408);
    assert_eq!(started.elapsed(), BODY_TIMEOUT);
    assert_released(&budget);
}

struct PanickingBody;
impl http_body::Body for PanickingBody {
    type Data = axum::body::Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        panic!("body poll panic");
    }
}
#[tokio::test]
async fn panic_returns_all_bytes_and_removes_organization() {
    let budget = std::sync::Arc::new(super::super::body_budget::BodyBudget::new(
        INFLIGHT_BODY_BYTES,
    ));
    let task_budget = budget.clone();
    let task = tokio::spawn(async move {
        super::super::body::read(
            axum::body::Body::new(PanickingBody),
            task_budget,
            Uuid::nil(),
        )
        .await
    });
    assert!(matches!(task.await, Err(error) if error.is_panic()));
    assert_released(&budget);
}

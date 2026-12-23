//! Overload protection of the whole ingest router (ADR-0009 «HTTP»: concurrency
//! limit, timeout, load-shed → 503). Outside in: `HandleErrorLayer → LoadShed →
//! in-flight limit → Timeout`. Both a shed request and the safety-net timeout
//! answer 503 `load_shed` (5 s ± 20 %, ADR-0002 §10) through the usual renderer,
//! so they reach `ingest_responses_total` like every other response.
//!
//! The in-flight limit is local: tower's `limit` feature needs `tokio-util`,
//! which the workspace lock does not carry for tower.
use super::{HttpConfig, response::HttpError};
use crate::{journal::UnavailableReason, retry::RetryJitter};
use axum::{BoxError, Router, error_handling::HandleErrorLayer, response::Response};
use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tower::{Layer, Service, ServiceBuilder, load_shed::error::Overloaded};

pub(super) fn protect(router: Router, config: &HttpConfig) -> Router {
    let jitter = config.retry_jitter.clone();
    // `Router::layer` wraps every route and the fallback separately: the slots
    // are created once here so that all of them share one limit.
    let slots = Arc::new(Semaphore::new(
        config.max_in_flight.min(Semaphore::MAX_PERMITS),
    ));
    router.layer(
        ServiceBuilder::new()
            .layer(HandleErrorLayer::new(move |error: BoxError| {
                let jitter = jitter.clone();
                async move { overloaded(&error, jitter.as_ref()) }
            }))
            .load_shed()
            .layer(InFlightLimitLayer { slots })
            .timeout(config.request_timeout),
    )
}

/// The router itself is infallible, so every error here is a shed request or
/// an elapsed safety net: both are overload, and the client sees no detail.
fn overloaded(_error: &BoxError, jitter: &dyn RetryJitter) -> Response {
    HttpError::unavailable(UnavailableReason::LoadShed).render(jitter)
}

#[derive(Clone)]
struct InFlightLimitLayer {
    slots: Arc<Semaphore>,
}
impl<S> Layer<S> for InFlightLimitLayer {
    type Service = InFlightLimit<S>;
    fn layer(&self, inner: S) -> Self::Service {
        InFlightLimit {
            inner,
            slots: self.slots.clone(),
            slot: None,
        }
    }
}

/// Ready only while a slot is free right now. There is no queue: `LoadShed`
/// above turns "not ready" into an immediate 503 instead of waiting.
struct InFlightLimit<S> {
    inner: S,
    slots: Arc<Semaphore>,
    slot: Option<OwnedSemaphorePermit>,
}
impl<S: Clone> Clone for InFlightLimit<S> {
    // A slot belongs to the request that took it, never to a clone.
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            slots: self.slots.clone(),
            slot: None,
        }
    }
}

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

impl<S, R> Service<R> for InFlightLimit<S>
where
    S: Service<R>,
    S::Error: Into<BoxError>,
    S::Future: Send + 'static,
    S::Response: Send + 'static,
{
    type Response = S::Response;
    type Error = BoxError;
    type Future = BoxFuture<Result<S::Response, BoxError>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        if self.slot.is_none() {
            let Ok(slot) = self.slots.clone().try_acquire_owned() else {
                // Waking keeps the `Service` contract for a caller that would
                // wait; `LoadShed` never does, so this costs nothing there.
                cx.waker().wake_by_ref();
                return Poll::Pending;
            };
            self.slot = Some(slot);
        }
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, request: R) -> Self::Future {
        let Some(slot) = self.slot.take() else {
            // Called without readiness: refuse rather than exceed the limit.
            return Box::pin(std::future::ready(Err(Overloaded::new().into())));
        };
        let response = self.inner.call(request);
        Box::pin(async move {
            // Held until the response is produced or the request is dropped.
            let _slot = slot;
            response.await.map_err(Into::into)
        })
    }
}

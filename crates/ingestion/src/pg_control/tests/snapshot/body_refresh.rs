//! The old full-share grant must not survive the body's fresh sampler cut.
use super::*;
use crate::http::ControlPlane;
use axum::body::Bytes;
use http_body::{Body as HttpBody, Frame};
use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::sync::oneshot;

struct GateBody {
    ready: oneshot::Receiver<Bytes>,
    started: Option<oneshot::Sender<()>>,
    finished: bool,
}
impl HttpBody for GateBody {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        if self.finished {
            return Poll::Ready(None);
        }
        if let Some(started) = self.started.take() {
            started.send(()).expect("body observer");
        }
        match Pin::new(&mut self.ready).poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(result) => {
                self.finished = true;
                Poll::Ready(Some(result.map(Frame::data).map_err(std::io::Error::other)))
            }
        }
    }
}
#[tokio::test(start_paused = true)]
async fn full_share_clearing_during_a_slow_body_rebuilds_the_real_admission_witness() {
    let rig = Rig::new();
    rig.budget.set(BudgetRead::snapshot(key_share_full()));
    let through = Through::new(&rig);
    let (release, ready) = oneshot::channel();
    let (started, polled) = oneshot::channel();
    let request = Request::builder()
        .method("POST")
        .uri(EVENTS_PATH)
        .header("content-type", "application/json")
        .header("x-metrilark-project", PUBLIC)
        .body(Body::new(GateBody {
            ready,
            started: Some(started),
            finished: false,
        }))
        .unwrap();
    let router = through.router.clone();
    let response = tokio::spawn(async move { call(&router, request).await });
    polled.await.unwrap();
    rig.budget.set(BudgetRead::snapshot(open_budget()));
    advance(secs(2)).await;
    through.core.lookup(&public(2)).await;
    settle().await;
    let current = through.core.admission_snapshot().unwrap().unwrap();
    assert!(!crate::journal_pg::signals(&current.budget, ORGANIZATION).organization_key_full);
    let now = through.clock.now();
    through.writer.journal.clocks.set_utc(now);
    let event = serde_json::json!({"schema_version":1,"event_id":"019a0015-0000-7000-8000-000000000001","name":"purchase","occurred_at":now});
    release.send(Bytes::from(event.to_string())).unwrap();
    let (status, _, body) = response.await.unwrap();
    assert_eq!(status, 202, "{body}");
    assert_eq!(through.writer.calls(), 1);
}
#[tokio::test(start_paused = true)]
async fn a_sampler_cut_updates_idle_organization_debt_while_a_body_is_waiting() {
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;
    let rig = Rig::new();
    let mut open = open_budget();
    open.global.n_live = 2;
    rig.budget.set(BudgetRead::snapshot(open.clone()));
    let through = Through::new(&rig);
    // Build exactly 1000 events of organization debt at t=4: 1440 sent,
    // less four seconds at 110 EPS. Distinct prefixes do not bind this case.
    for index in 0..15 {
        if index > 0 && index % 3 == 0 {
            advance(secs(1)).await;
        }
        let count = if index == 14 { 40 } else { 100 };
        let batch = serde_json::json!({"events":vec![serde_json::json!({});count]});
        let mut request = Request::builder()
            .method("POST")
            .uri(EVENTS_PATH)
            .header("content-type", "application/json")
            .header("x-metrilark-project", PUBLIC)
            .body(Body::from(batch.to_string()))
            .unwrap();
        request.extensions_mut().insert(ConnectInfo(
            format!("192.0.{index}.1:123")
                .parse::<SocketAddr>()
                .unwrap(),
        ));
        assert_eq!(call(&through.router, request).await.0, 202);
    }
    let (release, ready) = oneshot::channel();
    let (started, polled) = oneshot::channel();
    let mut request = Request::builder()
        .method("POST")
        .uri(EVENTS_PATH)
        .header("content-type", "application/json")
        .header("x-metrilark-project", PUBLIC)
        .body(Body::new(GateBody {
            ready,
            started: Some(started),
            finished: false,
        }))
        .unwrap();
    request.extensions_mut().insert(ConnectInfo(
        "198.51.100.1:123".parse::<SocketAddr>().unwrap(),
    ));
    let router = through.router.clone();
    let response = tokio::spawn(async move { call(&router, request).await });
    polled.await.unwrap();
    let mut high = key_share_full();
    high.global.n_live = 2;
    high.organizations.get_mut(&ORGANIZATION).unwrap().key_bytes =
        (u128::from(limits().organization_key_bytes) * 800).div_ceil(1000) as u64;
    rig.budget.set(BudgetRead::snapshot(high));
    advance(secs(2)).await;
    // A CP lookup publishes the cut; it does not call any rate limiter.
    through.core.lookup(&public(2)).await;
    settle().await;
    advance(secs(4)).await;
    release
        .send(Bytes::from(
            serde_json::json!({"events":vec![serde_json::json!({});100]}).to_string(),
        ))
        .unwrap();
    let (status, headers, body) = response.await.unwrap();
    assert_eq!(status, 429, "{body}");
    assert_eq!(body["scope"], "organization");
    assert_eq!(headers["retry-after"], "9");
}

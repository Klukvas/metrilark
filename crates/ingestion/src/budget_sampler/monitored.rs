//! Paging is driven by a timer, independent of recount retry backoff.
use super::{
    CycleDelta, HookError, SamplerConfig, SamplerCycleHook, SamplerError, SamplerEvent,
    SessionRefusal,
};
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use sqlx::postgres::PgConnectOptions;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::Instant;

const PAGE_AFTER: Duration = Duration::from_secs(300);

#[derive(Default)]
struct Waiting {
    since: Option<Instant>,
    paged: bool,
}

impl Waiting {
    fn observe(&mut self, event: &SamplerEvent, now: Instant) {
        match event {
            SamplerEvent::AwaitingSeed { .. } => {
                if self.since.is_none() {
                    self.since = Some(now);
                }
            }
            SamplerEvent::LeaderLost { .. }
            | SamplerEvent::LeaderAcquired
            | SamplerEvent::RecountDone { .. }
            | SamplerEvent::Closed
            | SamplerEvent::Stopping { .. }
            | SamplerEvent::Exit { .. } => {
                self.since = None;
                self.paged = false;
            }
            _ => {}
        }
    }
    fn deadline(&self) -> Option<Instant> {
        self.since
            .filter(|_| !self.paged)
            .map(|since| since + PAGE_AFTER + Duration::from_nanos(1))
    }
}

pub async fn run<H, F, S>(
    options: PgConnectOptions,
    config: SamplerConfig,
    hook: H,
    refusal: Arc<SessionRefusal>,
    shutdown: F,
    sink: S,
) -> Result<(), SamplerError>
where
    H: SamplerCycleHook,
    F: Future<Output = &'static str>,
    S: FnMut(SamplerEvent),
{
    let (sender, events) = tokio::sync::mpsc::unbounded_channel();
    let hook = Reporting {
        inner: hook,
        events: sender.clone(),
    };
    let running = super::runner::run(options, config, hook, refusal, shutdown, move |event| {
        let _ = sender.send(event);
    });
    monitor(running, events, sink).await
}

#[cfg(feature = "test-hooks")]
pub async fn run_with_test_hooks<H, F, S>(
    options: PgConnectOptions,
    config: SamplerConfig,
    hook: H,
    hooks: super::SamplerTestHooks,
    shutdown: F,
    sink: S,
) -> Result<(), SamplerError>
where
    H: SamplerCycleHook,
    F: Future<Output = &'static str>,
    S: FnMut(SamplerEvent),
{
    let (sender, events) = tokio::sync::mpsc::unbounded_channel();
    let hook = Reporting {
        inner: hook,
        events: sender.clone(),
    };
    let running =
        super::runner::run_with_test_hooks(options, config, hook, hooks, shutdown, move |event| {
            let _ = sender.send(event);
        });
    monitor(running, events, sink).await
}

/// Forwards the hook's own events (after `prepare`) into the event stream
/// of the runner, which itself only reports cycle failures.
struct Reporting<H> {
    inner: H,
    events: UnboundedSender<SamplerEvent>,
}

impl<H: SamplerCycleHook> SamplerCycleHook for Reporting<H> {
    async fn prepare(&self, observed_at: DateTime<Utc>) -> Result<(), HookError> {
        let prepared = self.inner.prepare(observed_at).await;
        for event in self.inner.take_events() {
            // The receiver lives in `monitor`, which outlives the runner.
            let _ = self.events.send(event);
        }
        prepared
    }
    async fn committed(&self, publication: super::CyclePublication) {
        self.inner.committed(publication).await;
    }
    async fn leadership_acquired(&self) {
        self.inner.leadership_acquired().await;
    }
    async fn leadership_lost(&self) {
        self.inner.leadership_lost().await;
    }
    async fn reporting_failed(&self) {
        self.inner.reporting_failed().await;
    }
    async fn published(
        &self,
        connection: &mut PgConnection,
        instance_id: &str,
    ) -> Result<(), SamplerError> {
        let result = self.inner.published(connection, instance_id).await;
        for event in self.inner.take_events() {
            let _ = self.events.send(event);
        }
        result
    }
    async fn apply(
        &self,
        transaction: &mut PgConnection,
        delta: &CycleDelta,
    ) -> Result<(), HookError> {
        self.inner.apply(transaction, delta).await
    }
}

async fn monitor<F, S>(
    running: F,
    mut events: tokio::sync::mpsc::UnboundedReceiver<SamplerEvent>,
    mut sink: S,
) -> Result<(), SamplerError>
where
    F: Future<Output = Result<(), SamplerError>>,
    S: FnMut(SamplerEvent),
{
    tokio::pin!(running);
    let mut waiting = Waiting::default();
    loop {
        let deadline = waiting.deadline();
        tokio::select! {
            biased;
            Some(event) = events.recv() => {
                let event = normalize(event);
                waiting.observe(&event, Instant::now());
                sink(event);
            }
            result = &mut running => {
                while let Ok(event) = events.try_recv() { sink(normalize(event)); }
                return result;
            }
            () = async {
                match deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            } => {
                waiting.paged = true;
                sink(SamplerEvent::SeedWaitingTooLong);
            }
        }
    }
}

fn normalize(event: SamplerEvent) -> SamplerEvent {
    match event {
        SamplerEvent::StepFailed {
            step: "budget_sampler_closed",
            ..
        } => SamplerEvent::Closed,
        event => event,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget_sampler::AwaitReason;
    #[tokio::test(start_paused = true)]
    async fn paging_is_strictly_after_five_minutes_and_resets_on_recovery() {
        let now = Instant::now();
        let mut waiting = Waiting::default();
        waiting.observe(
            &SamplerEvent::AwaitingSeed {
                reason: AwaitReason::SeedPresent,
            },
            now,
        );
        let deadline = waiting.deadline().expect("deadline");
        tokio::time::advance(PAGE_AFTER).await;
        assert!(Instant::now() < deadline);
        tokio::time::sleep_until(deadline).await;
        assert!(Instant::now() > now + PAGE_AFTER);
        waiting.paged = true;
        assert!(waiting.deadline().is_none());
        waiting.observe(
            &SamplerEvent::RecountDone {
                organizations: 0,
                direction: "none",
            },
            Instant::now(),
        );
        assert!(waiting.deadline().is_none());
        waiting.observe(
            &SamplerEvent::AwaitingSeed {
                reason: AwaitReason::OperationPending,
            },
            Instant::now(),
        );
        assert!(waiting.deadline().is_some());
        waiting.observe(&SamplerEvent::LeaderLost { step: "cycle" }, Instant::now());
        assert!(waiting.deadline().is_none());
    }
    #[tokio::test(start_paused = true)]
    async fn monitor_emits_one_error_page_and_rearms_only_after_recovery() {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let running = async move {
            sender
                .send(SamplerEvent::AwaitingSeed {
                    reason: AwaitReason::SeedPresent,
                })
                .expect("send");
            tokio::time::sleep(Duration::from_secs(301)).await;
            sender
                .send(SamplerEvent::RecountDone {
                    organizations: 0,
                    direction: "none",
                })
                .expect("send");
            tokio::time::sleep(Duration::from_secs(301)).await;
            Ok(())
        };
        let mut events = Vec::new();
        monitor(running, receiver, |event| events.push(event))
            .await
            .expect("monitor");
        assert_eq!(
            events
                .iter()
                .filter(|event| **event == SamplerEvent::SeedWaitingTooLong)
                .count(),
            1
        );
        assert_eq!(SamplerEvent::SeedWaitingTooLong.level(), "error");
    }
    struct Emitting;
    impl SamplerCycleHook for Emitting {
        async fn apply(
            &self,
            _transaction: &mut PgConnection,
            _delta: &CycleDelta,
        ) -> Result<(), HookError> {
            Ok(())
        }
        fn take_events(&self) -> Vec<SamplerEvent> {
            vec![SamplerEvent::QuotaWindowsUnavailable { reason: "timeout" }]
        }
    }

    #[tokio::test]
    async fn hook_events_reach_the_sink_after_prepare() {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let hook = Reporting {
            inner: Emitting,
            events: sender,
        };
        hook.prepare(Utc::now()).await.expect("prepare");
        assert_eq!(
            receiver.try_recv().expect("forwarded"),
            SamplerEvent::QuotaWindowsUnavailable { reason: "timeout" }
        );
    }
}

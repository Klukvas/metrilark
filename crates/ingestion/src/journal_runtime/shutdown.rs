use super::Sink;
use super::events::RuntimeEvent;
use crate::journal_lifecycle::{Lifecycle, LifecyclePools};
use sqlx::PgPool;
use std::future::Future;
use std::time::Duration;

/// Keep the pass alive until all pools reject returns to their idle queues.
pub(super) async fn interrupt<P, F, C>(pass: P, shutdown: F, close: C)
where
    P: Future<Output = ()>,
    F: Future<Output = &'static str>,
    C: FnOnce(),
{
    tokio::pin!(pass);
    tokio::select! {
        biased;
        _ = shutdown => close(),
        () = &mut pass => close(),
    }
}

pub(super) fn mark_closed(pools: &LifecyclePools, cleanup: &PgPool) {
    // SQLx marks a pool closed synchronously. Do this before dropping the pass:
    // its checked-out connections then send Terminate instead of awaiting ping.
    for pool in [cleanup, &pools.primary, &pools.detach, &pools.standby] {
        drop(pool.close());
    }
}

pub(super) async fn finish(
    lifecycle: Lifecycle,
    pools: &LifecyclePools,
    cleanup: &PgPool,
    sink: &Sink,
) {
    let closing = async {
        // Poll every pool's close even if Lifecycle::shutdown is still waiting
        // for its first session. Each idle socket is owned by a bounded future.
        tokio::join!(
            lifecycle.shutdown(),
            pools.primary.close(),
            pools.detach.close(),
            pools.standby.close(),
            cleanup.close(),
        );
    };
    if tokio::time::timeout(Duration::from_secs(5), closing)
        .await
        .is_err()
    {
        // Dropping the close futures also drops any idle sockets they own.
        RuntimeEvent::CloseTimedOut.emit(sink);
    }
}

#[cfg(test)]
mod tests {
    use super::interrupt;
    use std::future::{pending, poll_fn};
    use std::sync::{Arc, Mutex};
    use std::task::Poll;

    struct Dropped(Arc<Mutex<Vec<&'static str>>>);

    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.lock().expect("order").push("pass_dropped");
        }
    }

    #[tokio::test]
    async fn stop_closes_before_dropping_a_blocked_pass_and_skips_the_next_step() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let guard = Dropped(order.clone());
        let completed = order.clone();
        let pass = async move {
            let _guard = guard;
            pending::<()>().await;
            completed.lock().expect("order").push("next_step");
        };
        let mut first = true;
        let signal = poll_fn(|context| {
            if first {
                first = false;
                context.waker().wake_by_ref();
                Poll::Pending
            } else {
                Poll::Ready("shutdown")
            }
        });
        interrupt(pass, signal, || {
            order.lock().expect("order").push("pools_closed");
        })
        .await;
        assert_eq!(
            *order.lock().expect("order"),
            ["pools_closed", "pass_dropped"]
        );
    }
}

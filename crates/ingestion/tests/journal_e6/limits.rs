//! D7 (13): a cycle reads at most `cycle_rows` rows and stops once the bytes
//! before a row reach `cycle_bytes`; a cycle cut by its limits is followed at
//! once by the next one, so a backlog larger than one cycle converges within
//! one tick (no 5 s wait), deltas chain without gaps and the totals are exact.
use crate::fixture::{
    Rows, accepted, global, insert, lanes, now, organization, reset, sampler_cursor, written_at,
};
use crate::sampler::{PRODUCT_AUDIT, Recorder, Sampler, configured, fast};
use chrono::Duration as Span;
use metrilark_ingestion::budget_sampler::{
    CYCLE_INTERVAL, Lane, SamplerEvent, SamplerTestHooks, SamplerTimings,
};
use std::time::Duration;

const ROWS: i64 = 10;
const BYTES: i64 = 4_096;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn cycle_limits_bound_rows_and_bytes_and_the_backlog_converges() {
    let admin = reset().await;
    let backlog_at = now(&admin).await - Span::seconds(60);
    let mut small = Rows::new(organization(1), Lane::Main, 300, backlog_at);
    small.count = 45;
    let mut large = Rows::new(organization(2), Lane::Side, 3_000, backlog_at);
    large.count = 3;
    let mut tail = Rows::new(organization(1), Lane::Side, 130, backlog_at);
    tail.count = 12;
    let rows = [small, large, tail];
    let last = insert(&admin, &rows).await;
    let hook = Recorder::default();
    // The product tick: a second cycle of the backlog would wait 5 s.
    let timings = SamplerTimings {
        cycle: CYCLE_INTERVAL,
        ..fast()
    };
    let config = configured("e6-limits", timings, (ROWS, BYTES), PRODUCT_AUDIT);
    let sampler = Sampler::start(config, hook.clone(), SamplerTestHooks::default());
    let event = sampler
        .await_event("budget_sampler_catch_up", Duration::from_secs(15))
        .await;
    let deltas: Vec<_> = hook.deltas().into_iter().filter(|d| d.rows > 0).collect();
    assert!(deltas.len() >= 6, "{} cycles", deltas.len());
    assert_eq!(
        event,
        SamplerEvent::CatchUp {
            cycles: u32::try_from(deltas.len()).expect("cycles"),
            drained: true,
        },
        "every backlog cycle ran back to back in the first tick"
    );
    assert!(written_at(&admin).await.is_some());
    assert_eq!(sampler_cursor(&admin).await, Some(Some(last.clone())));
    for pair in deltas.windows(2) {
        assert_eq!(pair[1].from, pair[0].to, "contiguous ranges");
    }
    for delta in &deltas {
        assert!(delta.rows <= ROWS, "{delta:?}");
        // Bytes before the last row stay below the limit; one row always fits.
        assert!(delta.record_bytes < BYTES + 3_000, "{delta:?}");
    }
    let total: i64 = rows.iter().map(Rows::total).sum();
    assert_eq!(deltas.iter().map(|d| d.rows).sum::<i64>(), 60);
    assert_eq!(deltas.iter().map(|d| d.record_bytes).sum::<i64>(), total);
    assert_eq!(accepted(&admin).await, lanes(&rows), "exact accounting");
    assert!(global(&admin).await.values[8] < 5_000, "converged: no lag");
    assert_eq!(sampler.count("budget_sampler_catch_up"), 1);
    sampler.stop().await.expect("stop");
}

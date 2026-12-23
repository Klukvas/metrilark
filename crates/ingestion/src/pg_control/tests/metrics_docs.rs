use super::super::source::BudgetRead;
use super::super::touch::{KeyTouches, TouchFailed, TouchSender};
use super::{
    fakes::{Reply, Rig},
    public, settle,
};
use crate::http::{
    ControlPlane,
    tests::labels::{MetricLog, emit_documented_http_metrics},
};
use std::collections::BTreeSet;
use uuid::Uuid;

struct FailedTouch;
impl TouchSender for FailedTouch {
    async fn send(&self, _: Uuid, _: bool) -> Result<(), TouchFailed> {
        Err(TouchFailed)
    }
}

#[tokio::test(start_paused = true)]
async fn documented_ingest_support_metrics_equal_actual_emission_in_both_directions() {
    let log = MetricLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    emit_documented_http_metrics().await;
    crate::admission::observe_key_shares(&crate::admission::AdmissionSnapshot::update(
        std::sync::Arc::new(super::fakes::open_budget()),
        &Default::default(),
        tokio::time::Instant::now(),
    ));
    let rig = Rig::limited(1, 0);
    rig.loader.set(Reply::Fail);
    rig.budget.set(BudgetRead::Failed);
    rig.core.lookup(&public(1)).await;
    let touches = KeyTouches::new(FailedTouch);
    touches.used(Uuid::nil(), false);
    settle().await;
    let other_metrics = [
        "ingest_responses_total",
        "ingest_events_total",
        "ingest_rejected_total",
        "ingest_visitor_missing_ip_total",
        "ingest_cleaner_mismatch_total",
        "ingest_body_read_duration_seconds",
        "ingest_ack_duration_seconds",
    ];
    let emitted: BTreeSet<_> = log
        .samples()
        .into_iter()
        .map(|(name, _, _)| name)
        .filter(|name| !other_metrics.contains(&name.as_str()))
        .collect();
    assert_eq!(
        emitted.len(),
        21,
        "all twenty-one production metrics must be exercised"
    );
    let document = include_str!("../../../../../docs/operations/README.md");
    let section = document
        .split_once("<!-- BEGIN INGEST SUPPORT METRICS -->")
        .expect("metric section")
        .1
        .split_once("<!-- END INGEST SUPPORT METRICS -->")
        .expect("end section")
        .0;
    let documented: BTreeSet<_> = section
        .lines()
        .filter_map(|line| line.strip_prefix("| `"))
        .filter_map(|line| line.split_once('`'))
        .map(|(name, _)| name.to_owned())
        .collect();
    assert_eq!(
        emitted, documented,
        "missing emissions and undocumented names are both errors"
    );
    // Keep the label surface bounded while driving real instrumentation.
    assert!(
        log.counts("ingest_key_touch_skipped_total")
            .contains_key(&vec![("reason".to_owned(), "failed".to_owned())])
    );
}

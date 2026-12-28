//! ADR-0011: engagement signals give way when the side pool fills up. Every
//! other event, whatever its environment, is written as before.
use super::{super::*, labels::MetricLog, support::*};
use crate::{
    SourceClass,
    admission::{AdmissionSnapshot, tests::snapshot},
    budget_sampler::limits,
    journal::EnvKind,
    journal_pg::OrganizationBudget,
    record::BillClass,
};
use chrono::Duration;
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

/// The organization of [`resolved`] and a stranger.
const OWN: Uuid = Uuid::from_u128(1);
const OTHER: Uuid = Uuid::from_u128(77);
const STAGING_PUBLIC: &str = "mlk_stg_pk_000g40r40m30e209185gr38e1wgt96pd8";

/// A sampler cut with these bytes in the side pool and in one share of it.
fn filled(pool: u64, organization: Uuid, share: u64) -> AdmissionSnapshot {
    let cut = snapshot(1, 0, None);
    let mut budget = cut.budget.as_ref().clone();
    budget.global.side_pool_bytes = pool;
    budget.organizations = HashMap::from([(
        organization,
        OrganizationBudget {
            side_bytes: share,
            ..Default::default()
        },
    )]);
    AdmissionSnapshot {
        budget: Arc::new(budget),
        ..cut
    }
}
fn harness(env_kind: EnvKind, cut: AdmissionSnapshot) -> Harness {
    let mut record = resolved(SourceClass::PublicBrowser);
    record.tenant.env_kind = env_kind;
    let h = Harness::with(record);
    h.control.set_admission_snapshot(Ok(Some(cut)));
    h
}
async fn send(h: &Harness, body: Value) -> (u16, Value) {
    let mut request = request(SourceClass::PublicBrowser, body.to_string());
    if h.resolved.tenant.env_kind == EnvKind::Staging {
        let pid = STAGING_PUBLIC.parse().expect("header");
        request.headers_mut().insert("x-metrilark-project", pid);
    }
    let (status, _, body) = call(&h.router, request).await;
    (status, body)
}
fn signal() -> Value {
    json!({
        "schema_version": 1,
        "event_id": "019a0015-0000-7000-8000-000000000002",
        "name": "engagement",
        "occurred_at": now(),
        "pageview_id": ID,
        "engaged_ms": 1_000,
    })
}
fn journaled(h: &Harness) -> Vec<(String, BillClass)> {
    let records = h.writer.journal.snapshot().records;
    records
        .into_iter()
        .map(|record| (record.event_id, record.bill_class))
        .collect()
}

#[tokio::test]
async fn a_signal_is_shed_from_half_of_the_pool_or_of_its_share_and_written_below() {
    let l = limits();
    let (pool, share) = (l.side_pool_shed_bytes, l.organization_side_shed_bytes);
    let cases = [
        (filled(pool - 1, OWN, share - 1), false),
        (filled(pool, OWN, 0), true),
        (filled(0, OWN, share), true),
        // The share of a stranger is not this project's pressure.
        (filled(0, OTHER, share), false),
    ];
    for env_kind in [EnvKind::Production, EnvKind::Staging] {
        for (index, (cut, is_shed)) in cases.iter().enumerate() {
            let log = MetricLog::default();
            let _local = metrics::set_default_local_recorder(&log);
            let h = harness(env_kind, cut.clone());
            let (status, body) = send(&h, signal()).await;
            assert_eq!(status, 202, "{index}: {body}");
            let event_id = signal()["event_id"].clone();
            assert_eq!(
                body["results"],
                json!([{"index": 0, "event_id": event_id, "status": "accepted"}]),
                "{index}: the client cannot tell the two apart"
            );
            assert_eq!(h.writer.calls(), usize::from(!is_shed), "{index}");
            assert_eq!(journaled(&h).len(), usize::from(!is_shed), "{index}");
            let result = if *is_shed { "shed" } else { "accepted" };
            assert_eq!(
                log.counts("ingest_events_total"),
                [(vec![("result".to_owned(), result.to_owned())], 1)].into(),
                "{index}"
            );
        }
    }
}

/// One byte short of the refusal of staging: the pool is as full as an
/// admitted request can see it.
#[tokio::test]
async fn events_next_to_a_shed_signal_are_written_and_keep_their_place() {
    let l = limits();
    for env_kind in [EnvKind::Production, EnvKind::Staging] {
        let cut = filled(l.side_pool_bytes - 1, OWN, l.organization_side_bytes - 1);
        let h = harness(env_kind, cut);
        // The name alone does not make a signal.
        let mut named = event();
        named["event_id"] = json!("019a0015-0000-7000-8000-000000000003");
        named["name"] = json!("engagement");
        let mut broken = signal();
        broken["event_id"] = json!("019a0015-0000-7000-8000-000000000004");
        broken["occurred_at"] = json!(now() - Duration::days(2));
        let batch = json!({"events": [event(), signal(), named.clone(), broken]});
        let (status, body) = send(&h, batch).await;
        assert_eq!(status, 202, "{body}");
        let results: Vec<_> = body["results"]
            .as_array()
            .expect("results")
            .iter()
            .map(|result| (result["index"].clone(), result["status"].clone()))
            .collect();
        let expected = ["accepted", "accepted", "accepted", "rejected"];
        let expected: Vec<_> = expected
            .iter()
            .enumerate()
            .map(|(index, status)| (json!(index), json!(status)))
            .collect();
        assert_eq!(results, expected);
        assert_eq!(body["results"][3]["code"], "event_too_old");
        let named = named["event_id"].as_str().expect("id").to_owned();
        let written = [ID.to_owned(), named].map(|id| (id, BillClass::Billable));
        assert_eq!(journaled(&h), written);
    }
}

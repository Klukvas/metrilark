//! D7 (14): the size reconciliation (journal: Σ `record_bytes` of closed
//! leaves vs their `pg_total_relation_size`; keys: 225 × Σ keys vs Σ leaf
//! sizes) emits the closed `budget_sampler_size_mismatch` line above 20 %
//! once the compared volume reaches its minimum, and stays silent below it.
use crate::fixture::{Rows, hour_start, insert, organization, reset, settle};
use crate::sampler::{Recorder, Sampler, configured, fast};
use chrono::Duration as Span;
use metrilark_ingestion::budget_sampler::{
    AuditKind, AuditThresholds, CYCLE_BYTES, CYCLE_ROWS, Lane, SamplerEvent, SamplerTestHooks,
    SamplerTimings,
};
use sqlx::PgPool;
use std::time::Duration;

fn audited(min_compare_bytes: u64) -> Sampler {
    let timings = SamplerTimings {
        audit_every: Duration::from_secs(2),
        ..fast()
    };
    let thresholds = AuditThresholds {
        mismatch_permille: 200,
        min_compare_bytes,
    };
    let config = configured("e6-audit", timings, (CYCLE_ROWS, CYCLE_BYTES), thresholds);
    Sampler::start(config, Recorder::default(), SamplerTestHooks::default())
}

/// The journal side computed independently: (logical, physical) of closed leaves.
async fn journal_sides(admin: &PgPool) -> (i64, i64) {
    let physical: i64 = sqlx::query_scalar("SELECT sum(pg_total_relation_size(t.relid))::bigint FROM pg_partition_tree('journal.event') t JOIN pg_class c ON c.oid = t.relid WHERE t.isleaf AND split_part(pg_get_expr(c.relpartbound, c.oid), '''', 4)::timestamptz <= clock_timestamp()")
        .fetch_one(admin)
        .await
        .expect("physical");
    let logical: i64 = sqlx::query_scalar("SELECT COALESCE(sum(record_bytes), 0)::bigint FROM journal.event WHERE accepted_at < date_trunc('hour', clock_timestamp(), 'UTC')")
        .fetch_one(admin)
        .await
        .expect("logical");
    (logical, physical)
}

fn mismatches(sampler: &Sampler) -> Vec<(AuditKind, u32)> {
    sampler
        .events()
        .into_iter()
        .filter_map(|event| match event {
            SamplerEvent::SizeMismatch { kind, permille } => Some((kind, permille)),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn size_mismatch_above_twenty_percent_is_signalled() {
    let admin = reset().await;
    let previous = hour_start(&admin).await - Span::hours(1);
    let mut rows = Rows::new(
        organization(1),
        Lane::Main,
        2_000,
        previous + Span::minutes(3),
    );
    rows.count = 20;
    let last = insert(&admin, &[rows]).await;
    // Below the minimum compared volume: never a signal.
    let quiet = audited(1 << 40);
    settle(&admin, &last).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(mismatches(&quiet).is_empty(), "{:?}", quiet.lines());
    quiet.stop().await.expect("stop");
    let loud = audited(1);
    crate::fixture::eventually("both kinds signalled", Duration::from_secs(20), || async {
        let kinds: Vec<AuditKind> = mismatches(&loud).iter().map(|(kind, _)| *kind).collect();
        kinds.contains(&AuditKind::Journal) && kinds.contains(&AuditKind::Keys)
    })
    .await;
    let (logical, physical) = journal_sides(&admin).await;
    assert_eq!(logical, 40_000);
    let expected = u32::try_from(logical.abs_diff(physical) * 1_000 / physical.unsigned_abs())
        .expect("permille");
    let journal = mismatches(&loud)
        .into_iter()
        .find(|(kind, _)| *kind == AuditKind::Journal)
        .expect("journal");
    assert_eq!(journal.1, expected, "|logical − physical| ‰ of physical");
    assert!(expected > 200);
    let line = loud
        .lines()
        .into_iter()
        .find(|line| line["code"] == "budget_sampler_size_mismatch")
        .expect("line");
    assert_eq!(line["level"], "WARN", "{line}");
    assert!(line["sampler_kind"].is_string(), "{line}");
    assert!(line["sampler_permille"].is_u64(), "{line}");
    assert!(
        !line.to_string().contains(&organization(1).to_string()),
        "no organization in the line"
    );
    loud.stop().await.expect("stop");
}

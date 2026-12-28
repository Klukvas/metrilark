//! D7 (2), (3): exact accounting per organization and lane, raw hourly
//! `quota_usage` read back Covered by `quota_usage_hourly`, and the ⊥ cursor
//! counting the first event (seq 101) exactly once.
use crate::fixture::{
    Rows, accepted, await_cycle, exec_ok, hour_start, insert, lanes, now, organization, project,
    reset, sampler_cursor, settle, snapshot,
};
use crate::sampler::Sampler;
use chrono::{DateTime, Duration as Span, Utc};
use metrilark_ingestion::budget_sampler::{Lane, SamplerEvent};
use sqlx::{PgPool, Row as _};
use std::collections::BTreeMap;
use std::time::Duration;
use uuid::Uuid;

type QuotaKey = (Uuid, Uuid, i16, i16, i16, DateTime<Utc>);

async fn quota(admin: &PgPool) -> BTreeMap<QuotaKey, i64> {
    sqlx::query("SELECT organization_id, project_id, env_kind, source_class, bill_class, hour_utc, count FROM journal.quota_usage")
        .fetch_all(admin)
        .await
        .expect("quota_usage")
        .iter()
        .map(|r| ((r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5)), r.get(6)))
        .collect()
}

fn expected_quota(
    rows: &[Rows],
    hour: impl Fn(DateTime<Utc>) -> DateTime<Utc>,
) -> BTreeMap<QuotaKey, i64> {
    let mut counts = BTreeMap::new();
    for row in rows {
        let key = (
            row.organization,
            row.project,
            row.env_kind,
            row.source_class,
            row.bill_class,
            hour(row.accepted_at),
        );
        *counts.entry(key).or_insert(0) += row.count;
    }
    counts
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn bottom_cursor_counts_the_first_event_101_exactly_once() {
    let admin = reset().await;
    exec_ok(&admin, "SELECT setval('journal.event_seq', 100)").await;
    let sampler = Sampler::plain("e6-bottom");
    sampler
        .await_event("budget_sampler_cursor_initialized", Duration::from_secs(10))
        .await;
    await_cycle(&admin, Duration::from_secs(10)).await;
    assert_eq!(
        sampler_cursor(&admin).await,
        Some(None),
        "⊥ of generation 1"
    );
    assert!(accepted(&admin).await.is_empty());
    let first = Rows::new(organization(1), Lane::Main, 500, now(&admin).await);
    let position = insert(&admin, &[first]).await;
    assert_eq!(position.1, 101, "the first event after ⊥ is 101");
    settle(&admin, &position).await;
    for _ in 0..3 {
        await_cycle(&admin, Duration::from_secs(5)).await;
        assert_eq!(
            accepted(&admin).await,
            lanes(&[first]),
            "counted exactly once"
        );
        assert_eq!(quota(&admin).await.values().sum::<i64>(), 1);
    }
    assert_eq!(sampler.count("budget_sampler_cursor_initialized"), 1);
    sampler.stop().await.expect("stop");
    // Restart: J = ⊥, Sc = 101 → processed 0 + Σ(⊥, 101] = the same bytes.
    let again = Sampler::plain("e6-bottom");
    let done = again
        .await_event("budget_sampler_recount_done", Duration::from_secs(10))
        .await;
    assert_eq!(
        done,
        SamplerEvent::RecountDone {
            organizations: 1,
            direction: "add"
        }
    );
    await_cycle(&admin, Duration::from_secs(10)).await;
    await_cycle(&admin, Duration::from_secs(5)).await;
    assert_eq!(accepted(&admin).await, lanes(&[first]));
    assert_eq!(quota(&admin).await.values().sum::<i64>(), 1);
    assert_eq!(again.count("budget_sampler_cursor_initialized"), 0);
    again.stop().await.expect("stop");
}

fn mixed(at: DateTime<Utc>) -> Vec<Rows> {
    let (a, b) = (organization(1), organization(2));
    let row =
        |organization, project, env_kind, source_class, bill_class, record_bytes, count| Rows {
            organization,
            project,
            env_kind,
            source_class,
            bill_class,
            record_bytes,
            accepted_at: at,
            count,
        };
    vec![
        // lane 1: production and not diagnostic (bill 1 and 2).
        row(a, project(1), 1, 1, 1, 1_000, 3),
        row(a, project(1), 1, 2, 2, 700, 2),
        row(a, project(2), 1, 1, 1, 333, 1),
        // lane 2: diagnostic production, staging of any bill class.
        row(a, project(1), 1, 1, 3, 450, 2),
        row(a, project(2), 2, 2, 1, 260, 4),
        row(b, project(3), 2, 1, 3, 121, 5),
        row(b, project(3), 2, 1, 2, 9_999, 1),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn lanes_and_quota_usage_are_exact_and_hourly_is_covered() {
    let admin = reset().await;
    let open = hour_start(&admin).await;
    let previous = open - Span::hours(1);
    let closed = mixed(previous + Span::minutes(10));
    let current = mixed(now(&admin).await);
    let sampler = Sampler::plain("e6-lanes");
    insert(&admin, &closed[..3]).await;
    insert(&admin, &closed[3..]).await;
    let last = insert(&admin, &current).await;
    settle(&admin, &last).await;
    let all: Vec<Rows> = closed.iter().chain(&current).copied().collect();
    let expected = lanes(&all);
    assert_eq!(accepted(&admin).await, expected);
    let hour = |at: DateTime<Utc>| if at < open { previous } else { open };
    assert_eq!(quota(&admin).await, expected_quota(&all, hour));
    check_snapshot(&admin, &expected, 0).await;
    // Worker progress (3-02 stand-in) lowers the unprocessed bytes only.
    let a_main = expected[&(organization(1), 1)];
    crate::fixture::set_processed(&admin, organization(1), Lane::Main, a_main - 7).await;
    await_cycle(&admin, Duration::from_secs(5)).await;
    check_snapshot(&admin, &expected, a_main - 7).await;
    assert_eq!(
        accepted(&admin).await,
        expected,
        "processed never moves accepted"
    );
    covered(&admin, previous, open, &closed).await;
    sampler.stop().await.expect("stop");
}

/// Global and organization rows of one cycle; `processed` of (A, lane 1).
async fn check_snapshot(admin: &PgPool, expected: &BTreeMap<(Uuid, i16), i64>, processed: i64) {
    let rows = snapshot(admin).await;
    let total: i64 = expected.values().sum::<i64>() - processed;
    let side: i64 = expected
        .iter()
        .filter(|((_, l), _)| *l == 2)
        .map(|(_, b)| b)
        .sum();
    let global = rows.iter().find(|r| r.scope == "global").expect("global");
    assert_eq!(global.values[..4], [total, total, side, side]);
    assert_eq!(global.mode, "synchronous");
    assert!(global.values[7] >= 1, "n_live counts the own heartbeat");
    for organization in [organization(1), organization(2)] {
        let own = rows
            .iter()
            .find(|r| r.organization == Some(organization))
            .expect("organization row");
        let mine = |lane: i16| expected.get(&(organization, lane)).copied().unwrap_or(0);
        let own_processed = if organization == crate::fixture::organization(1) {
            processed
        } else {
            0
        };
        assert_eq!(
            own.values[..4],
            [total, mine(1) + mine(2) - own_processed, side, mine(2)],
            "organization row carries the global fields of the same cycle"
        );
        assert_eq!(own.values[4], global.values[4], "key_bytes copy");
        assert_eq!(
            own.values[6..],
            global.values[6..],
            "free/n_live/lag copies"
        );
        assert_eq!(
            own.written_at, global.written_at,
            "one written_at per cycle"
        );
    }
}

/// `quota_usage_hourly` over the closed hour: Covered (header, rows) with
/// the exact billable/diagnostic counts and the sampler cursor as the cut.
async fn covered(admin: &PgPool, from: DateTime<Utc>, to: DateTime<Utc>, closed: &[Rows]) {
    let rows = sqlx::query("SELECT evidence_kind, cut_txid::text, cut_seq, organization_id, project_id, env_kind, source_class, hour_utc, billable, diagnostic FROM journal.quota_usage_hourly($1, $2)")
        .bind(from)
        .bind(to)
        .fetch_all(admin)
        .await
        .expect("quota_usage_hourly");
    let header = rows.first().expect("header");
    assert_eq!(
        header.get::<String, _>(0),
        "header",
        "Covered, not unavailable"
    );
    let cursor = sampler_cursor(admin).await.flatten().expect("cursor");
    assert_eq!(
        (
            header.get::<Option<String>, _>(1),
            header.get::<Option<i64>, _>(2)
        ),
        (Some(cursor.0), Some(cursor.1))
    );
    let mut wanted: BTreeMap<(Uuid, Uuid, String, String), (i64, i64)> = BTreeMap::new();
    for row in closed.iter().filter(|r| r.bill_class != 2) {
        let env = if row.env_kind == 1 {
            "production"
        } else {
            "staging"
        };
        let source = if row.source_class == 1 {
            "public_browser"
        } else {
            "trusted_server"
        };
        let entry = wanted
            .entry((row.organization, row.project, env.into(), source.into()))
            .or_insert((0, 0));
        if row.bill_class == 1 {
            entry.0 += row.count;
        } else {
            entry.1 += row.count;
        }
    }
    let actual: BTreeMap<_, _> = rows[1..]
        .iter()
        .map(|r| {
            assert_eq!(r.get::<String, _>(0), "row");
            assert_eq!(r.get::<DateTime<Utc>, _>(7), from);
            (
                (r.get(3), r.get(4), r.get(5), r.get(6)),
                (r.get(8), r.get(9)),
            )
        })
        .collect();
    assert_eq!(
        actual, wanted,
        "exact hourly sums, bill_class 2 outside both columns"
    );
}

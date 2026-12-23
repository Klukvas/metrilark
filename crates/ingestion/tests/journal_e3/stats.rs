//! After real ingest_writer inserts and ANALYZE, no sensitive statistics exist.
//! Only the E3 fixture leaves are covered here; the product leaves and their
//! stats 0 before the first data are S5's check (T28a).
use crate::support::{
    Batch, Business, Event, Outcome, admin, environment, event_id, exec, harness, outcomes,
    production, write_now,
};
use metrilark_ingestion::journal_pg::TestHooks;

const SENSITIVE: &str = "SELECT c.relname::text, a.attname::text FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid WHERE c.relnamespace = 'journal'::regnamespace AND c.relkind IN ('r', 'p') AND a.attnum > 0 AND NOT a.attisdropped AND a.atttypid IN ('text'::regtype, 'bytea'::regtype) AND (c.relname IN ('event', 'dedup_event_key', 'dedup_business_key') OR c.relname LIKE 'e3\\_%') ORDER BY 1, 2";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn analyze_keeps_sensitive_statistics_empty() {
    let admin = admin().await;
    let harness = harness(1, production(), TestHooks::default()).await;
    let business = Some(Business {
        name: "signup".into(),
        tags: vec![(1, [0xf1; 16])],
    });
    let event = Event {
        business,
        ..Event::new(&event_id("stats"))
    };
    let batch = Batch::new(environment(), vec![event, Event::new(&event_id("stats2"))]);
    assert_eq!(
        outcomes(write_now(&harness, &batch).await).0,
        vec![Outcome::Accepted, Outcome::Accepted]
    );
    exec(
        &admin,
        "ANALYZE journal.event, journal.dedup_event_key, journal.dedup_business_key",
    )
    .await
    .expect("analyze parents");
    let leaves: Vec<String> = sqlx::query_scalar("SELECT c.relname::text FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid WHERE c.relnamespace = 'journal'::regnamespace AND c.relkind = 'r' ORDER BY 1")
        .fetch_all(&admin)
        .await
        .expect("leaves");
    let quoted: Vec<String> = leaves
        .iter()
        .map(|leaf| format!("journal.\"{leaf}\""))
        .collect();
    exec(&admin, &format!("ANALYZE {}", quoted.join(", ")))
        .await
        .expect("analyze leaves");
    // The text/bytea columns, by fact, on parents and every fixture leaf.
    let columns: Vec<(String, String)> = sqlx::query_as(SENSITIVE)
        .fetch_all(&admin)
        .await
        .expect("columns");
    let mut names: Vec<&str> = columns.iter().map(|(_, column)| column.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(
        names,
        [
            "bk_tag",
            "event_id",
            "fp_tag",
            "name",
            "original_event_id",
            "payload"
        ]
    );
    assert!(
        columns.len() > 3 * 6,
        "parents and leaves covered: {}",
        columns.len()
    );
    let retained: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_statistic s JOIN pg_class c ON c.oid = s.starelid JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = s.staattnum WHERE c.relnamespace = 'journal'::regnamespace AND a.atttypid IN ('text'::regtype, 'bytea'::regtype)")
        .fetch_one(&admin)
        .await
        .expect("pg_statistic");
    assert_eq!(retained, 0, "no pg_statistic row for any text/bytea column");
    let visible: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_stats WHERE schemaname = 'journal' AND attname IN ('payload', 'event_id', 'name', 'original_event_id', 'fp_tag', 'bk_tag')")
        .fetch_one(&admin)
        .await
        .expect("pg_stats");
    assert_eq!(visible, 0);
    let extended: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_statistic_ext WHERE stxnamespace = 'journal'::regnamespace",
    )
    .fetch_one(&admin)
    .await
    .expect("pg_statistic_ext");
    assert_eq!(extended, 0, "no extended statistics");
    // Positive control: ANALYZE did collect the non-sensitive columns.
    let collected: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_statistic s JOIN pg_class c ON c.oid = s.starelid JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = s.staattnum WHERE c.relnamespace = 'journal'::regnamespace AND a.attname = 'accepted_at'")
        .fetch_one(&admin)
        .await
        .expect("pg_statistic accepted_at");
    assert!(collected > 0, "ANALYZE ran on the written leaves");
}

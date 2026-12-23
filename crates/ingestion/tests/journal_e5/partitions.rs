//! UTC hourly leaves of journal_part: 72 h precreation, the 48 h signal,
//! statistics 0 before data, foreign leaves.
use crate::support::*;
use chrono::Duration as Span;
use metrilark_ingestion::journal_lifecycle::{
    LifecycleEvent, LifecycleTimings, PARENTS, floor_hour,
};
use sqlx::Row;

#[tokio::test]
#[ignore]
async fn precreation_creates_seventy_two_hourly_utc_leaves_without_default() {
    let admin = admin().await;
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let start = floor_hour(now(&admin).await);
    let catalog = lifecycle.discover().await.expect("discover");
    let created = lifecycle
        .precreate(now(&admin).await, &catalog, usize::MAX)
        .await
        .expect("precreate");
    assert!(created > 0 || catalog.leaves.len() >= 3 * 72);
    let catalog = lifecycle.discover().await.expect("discover");
    assert!(catalog.foreign.is_empty(), "{:?}", catalog.foreign);
    for parent in PARENTS {
        for offset in 0..72 {
            let hour = start + Span::hours(offset);
            assert!(catalog.leaf(parent, hour).is_some(), "{parent} {hour}");
        }
    }
    // Every product leaf: journal_part, journal_maint (hour shape: `discover` above).
    let bad: i64 = sqlx::query("SELECT count(*) FROM pg_inherits h JOIN pg_class c ON c.oid = h.inhrelid \
        WHERE h.inhparent IN ('journal.event'::regclass, 'journal.dedup_event_key'::regclass, 'journal.dedup_business_key'::regclass) \
          AND (c.relnamespace <> 'journal_part'::regnamespace OR pg_get_userbyid(c.relowner) <> 'journal_maint')")
        .fetch_one(&admin)
        .await
        .expect("leaves")
        .get(0);
    assert_eq!(bad, 0);
    let defaults: i64 = sqlx::query("SELECT count(*) FROM pg_partitioned_table WHERE partrelid IN ('journal.event'::regclass, 'journal.dedup_event_key'::regclass, 'journal.dedup_business_key'::regclass) AND partdefid <> 0")
        .fetch_one(&admin)
        .await
        .expect("default")
        .get(0);
    assert_eq!(defaults, 0, "no DEFAULT partition");
    let grants: i64 = sqlx::query("SELECT count(*) FROM pg_class c WHERE c.relnamespace = 'journal_part'::regnamespace AND c.relacl IS NOT NULL")
        .fetch_one(&admin)
        .await
        .expect("acl")
        .get(0);
    assert_eq!(grants, 0, "no grants on leaves");
    assert!(
        lifecycle.margin_low(now(&admin).await, &catalog).is_empty(),
        "{:?}",
        codes(&events)
    );
}

#[tokio::test]
#[ignore]
async fn new_leaf_statistics_zero_before_data_and_analyze_keeps_none() {
    let admin = admin().await;
    let maint = maint().await;
    let hour = pair_hour(&admin).await;
    for parent in PARENTS {
        let leaf = create_leaf(&maint, parent, hour).await;
        // Before any data: every text/bytea/jsonb/array column has target 0.
        let open: i64 = sqlx::query("SELECT count(*) FROM pg_attribute a WHERE a.attrelid = $1::bigint::oid AND a.attnum > 0 AND NOT a.attisdropped \
            AND (a.atttypid IN ('text'::regtype, 'bytea'::regtype, 'jsonb'::regtype) OR a.atttypid IN (SELECT oid FROM pg_type WHERE typcategory = 'A')) \
            AND a.attstattarget IS DISTINCT FROM 0")
            .bind(leaf)
            .fetch_one(&admin)
            .await
            .expect("targets")
            .get(0);
        assert_eq!(
            open, 0,
            "{parent}: sensitive statistics targets before data"
        );
        let rows: i64 =
            sqlx::query("SELECT reltuples::bigint FROM pg_class WHERE oid = $1::bigint::oid")
                .bind(leaf)
                .fetch_one(&admin)
                .await
                .expect("rows")
                .get(0);
        assert!(rows <= 0, "{parent}: created empty");
    }
    // Data, then ANALYZE: statistics exist only for non-sensitive columns.
    let pair = Pair {
        event_hour: hour,
        business_hour: hour,
        event_leaf: 0,
        business_leaf: None,
        operation_id: uuid::Uuid::nil(),
        canary_event: "e5statsANALYZE00".into(),
        canary_tag: b"STATSANALYZE0000".to_vec(),
    };
    insert_rows(&maint, &pair, 200, 0, 1).await;
    sqlx::query("INSERT INTO journal.dedup_business_key (environment_id, name, bk_tag, kid, accepted_at, organization_id, original_event_id) SELECT gen_random_uuid(), 'n' || g, substring(sha256(g::text::bytea) from 1 for 16), 1, $1::timestamptz + g * interval '1 second', gen_random_uuid(), 'o' || g FROM generate_series(1, 200) g")
        .bind(hour)
        .execute(&maint)
        .await
        .expect("business rows");
    let name = format!("journal_part.dedup_event_key_p{}", hour.format("%Y%m%d%H"));
    let business = format!(
        "journal_part.dedup_business_key_p{}",
        hour.format("%Y%m%d%H")
    );
    ddl(&admin, format!("ANALYZE {name}; ANALYZE {business}"))
        .await
        .expect("analyze");
    let row = sqlx::query("SELECT count(*) FILTER (WHERE a.atttypid IN ('text'::regtype, 'bytea'::regtype)), count(*) FILTER (WHERE a.atttypid NOT IN ('text'::regtype, 'bytea'::regtype)) \
        FROM pg_statistic s JOIN pg_attribute a ON a.attrelid = s.starelid AND a.attnum = s.staattnum WHERE s.starelid IN ($1::regclass, $2::regclass)")
        .bind(&name)
        .bind(&business)
        .fetch_one(&admin)
        .await
        .expect("statistics");
    let (sensitive, other): (i64, i64) = (row.get(0), row.get(1));
    assert_eq!(sensitive, 0, "ANALYZE kept no text/bytea statistics");
    assert!(other > 0, "ANALYZE did run on the other columns");
}

#[tokio::test]
#[ignore]
async fn margin_below_forty_eight_hours_is_signalled_and_restored() {
    let admin = admin().await;
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let catalog = lifecycle.discover().await.expect("discover");
    lifecycle
        .precreate(now(&admin).await, &catalog, usize::MAX)
        .await
        .expect("precreate");
    // Lose the forward leaves of the business keytable beyond now + 40 h.
    let cut = floor_hour(now(&admin).await) + Span::hours(40);
    let catalog = lifecycle.discover().await.expect("discover");
    for leaf in catalog
        .leaves
        .iter()
        .filter(|leaf| leaf.parent == "dedup_business_key" && leaf.hour >= cut)
    {
        ddl(
            &admin,
            format!(
                "DROP TABLE journal_part.dedup_business_key_p{}",
                leaf.hour.format("%Y%m%d%H")
            ),
        )
        .await
        .expect("drop forward");
    }
    let catalog = lifecycle.discover().await.expect("discover");
    assert_eq!(
        lifecycle.margin_low(now(&admin).await, &catalog),
        ["dedup_business_key"]
    );
    assert!(events.lock().expect("events").iter().any(|event| matches!(event,
        LifecycleEvent::PartitionMarginLow { parent: "dedup_business_key", margin_minutes } if *margin_minutes < 48 * 60)));
    let created = lifecycle
        .precreate(now(&admin).await, &catalog, usize::MAX)
        .await
        .expect("restore");
    assert!(created >= 32, "{created}");
    let catalog = lifecycle.discover().await.expect("discover");
    assert!(lifecycle.margin_low(now(&admin).await, &catalog).is_empty());
}

#[tokio::test]
#[ignore]
async fn foreign_or_misaligned_leaf_is_incident_and_untouched() {
    let admin = admin().await;
    let base = floor_hour(now(&admin).await) - Span::days(40);
    let (from, to) = (base + Span::minutes(30), base + Span::minutes(90));
    ddl(&admin, format!(
        "CREATE TABLE journal_part.dedup_event_key_odd PARTITION OF journal.dedup_event_key FOR VALUES FROM ('{}') TO ('{}'); \
         ALTER TABLE journal_part.dedup_event_key_odd OWNER TO journal_maint",
        from.to_rfc3339(), to.to_rfc3339()
    ))
    .await
    .expect("odd leaf");
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let catalog = lifecycle.discover().await.expect("discover");
    assert_eq!(catalog.foreign.len(), 1);
    assert!(codes(&events).contains(&"journal_lifecycle_foreign_leaf"));
    assert!(incident_reasons(&events).contains(&"foreign_leaf"));
    lifecycle.tick().await.expect("tick");
    let present: bool =
        sqlx::query("SELECT to_regclass('journal_part.dedup_event_key_odd') IS NOT NULL")
            .fetch_one(&admin)
            .await
            .expect("odd")
            .get(0);
    assert!(present, "a foreign leaf is never touched");
    ddl(
        &admin,
        "DROP TABLE journal_part.dedup_event_key_odd".to_owned(),
    )
    .await
    .expect("cleanup");
}

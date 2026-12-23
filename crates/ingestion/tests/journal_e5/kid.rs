//! Retired-kid cut: old-kid rows, the in-flight bound on the primary and the
//! strict inequality; unknown inputs close (incident + closure point).
use crate::support::*;
use chrono::Duration as Span;
use metrilark_ingestion::journal_lifecycle::{KidCut, LifecycleTimings, RetiredKidEvidence};
use sqlx::Connection;
use std::str::FromStr;

#[tokio::test]
#[ignore]
async fn retired_kid_cut_proven_by_rows_and_inflight_bound() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair_with(&admin, &maint, 300, 100, true, 7).await;
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let confirmed = now(&admin).await;
    // Old-kid rows end at t + 300 s (event leaf); rotation at t.
    let evidence = RetiredKidEvidence {
        kid: 7,
        rotation_at: pair.event_hour,
        writers_confirmed_at: confirmed,
    };
    let (cut, measured) = lifecycle.retired_kid_cut(&evidence).await.expect("cut");
    assert_eq!(
        measured.max_accepted_at,
        Some(pair.event_hour + Span::seconds(300))
    );
    assert!(measured.inflight_cut_proven && measured.inventory_complete);
    assert_eq!(cut, KidCut::Proven);
    // The same rows against a rotation 3 h earlier violate max < rotation + 147 min.
    let early = RetiredKidEvidence {
        rotation_at: pair.event_hour - Span::hours(3),
        ..evidence
    };
    let (cut, _) = lifecycle.retired_kid_cut(&early).await.expect("cut");
    assert_eq!(cut, KidCut::Violated);
    assert!(incident_reasons(&events).contains(&"kid_cut_violated"));
    assert!(codes(&events).contains(&"journal_lifecycle_admission_closed"));
}

#[tokio::test]
#[ignore]
async fn unknown_or_late_kid_cut_closes() {
    let admin = admin().await;
    let options = sqlx::postgres::PgConnectOptions::from_str(&env("METRILARK_E5_INGEST_URL"))
        .expect("ingest url")
        .ssl_mode(sqlx::postgres::PgSslMode::Disable);
    let mut writer = sqlx::PgConnection::connect_with(&options)
        .await
        .expect("ingest_writer");
    sqlx::query("BEGIN")
        .execute(&mut writer)
        .await
        .expect("begin");
    sqlx::query("SELECT 1")
        .execute(&mut writer)
        .await
        .expect("in flight");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let confirmed = now(&admin).await;
    let evidence = RetiredKidEvidence {
        kid: 8,
        rotation_at: confirmed - Span::hours(1),
        writers_confirmed_at: confirmed,
    };
    let (cut, measured) = lifecycle.retired_kid_cut(&evidence).await.expect("cut");
    assert!(
        !measured.inflight_cut_proven,
        "a writer transaction older than the confirmation is in flight"
    );
    assert_eq!(cut, KidCut::Unknown("inflight"));
    assert!(incident_reasons(&events).contains(&"kid_cut_inflight_unknown"));
    sqlx::query("ROLLBACK")
        .execute(&mut writer)
        .await
        .expect("rollback");
    writer.close().await.expect("close");
    // A foreign leaf makes the inventory unknown.
    let base =
        metrilark_ingestion::journal_lifecycle::floor_hour(now(&admin).await) - Span::days(41);
    ddl(&admin, format!(
        "CREATE TABLE journal_part.dedup_business_key_odd PARTITION OF journal.dedup_business_key FOR VALUES FROM ('{}') TO ('{}')",
        (base + Span::minutes(15)).to_rfc3339(), (base + Span::minutes(75)).to_rfc3339()
    ))
    .await
    .expect("odd leaf");
    let later = RetiredKidEvidence {
        writers_confirmed_at: now(&admin).await,
        ..evidence
    };
    let (cut, _) = lifecycle.retired_kid_cut(&later).await.expect("cut");
    ddl(
        &admin,
        "DROP TABLE journal_part.dedup_business_key_odd".to_owned(),
    )
    .await
    .expect("cleanup");
    assert_eq!(cut, KidCut::Unknown("inventory"));
    // A confirmation in the future is refused by the primary itself.
    let future = RetiredKidEvidence {
        writers_confirmed_at: now(&admin).await + Span::hours(1),
        ..evidence
    };
    assert!(lifecycle.retired_kid_cut(&future).await.is_err());
}

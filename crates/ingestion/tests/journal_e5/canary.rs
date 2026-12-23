//! Canary event_id/bk_tag in both leaves: after the round a scan of the data
//! directory without pg_wal finds nothing on either node; matches in pg_wal
//! are recorded honestly as the WAL tail (outside the privacy boundary).
use crate::support::*;
use metrilark_ingestion::journal_lifecycle::{LifecycleTimings, RoundOutcome};

fn matches(container: &str, needle: &str, wal: bool) -> usize {
    let mut args = vec!["grep", "-rlaF", "-e", needle];
    let wal_dir = format!("{PGDATA}/pg_wal");
    if wal {
        args.push(&wal_dir);
    } else {
        args.extend(["--exclude-dir=pg_wal", PGDATA]);
    }
    let out = exec(container, "postgres", &args);
    assert!(
        matches!(out.status.code(), Some(0 | 1)),
        "grep failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).lines().count()
}

#[tokio::test]
#[ignore]
async fn canary_absent_from_data_dir_wal_tail_recorded() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 200, 200).await;
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    assert!(
        matches!(
            lifecycle.drive(pair.event_hour).await.expect("drive"),
            RoundOutcome::Complete { .. }
        ),
        "{:?}",
        codes(&events)
    );
    let tag = String::from_utf8(pair.canary_tag.clone()).expect("ascii tag");
    for (node, container) in [
        ("primary", primary_container()),
        ("standby", standby_container()),
    ] {
        for (label, needle) in [
            ("event_id", pair.canary_event.as_str()),
            ("bk_tag", tag.as_str()),
        ] {
            assert_eq!(
                matches(&container, needle, false),
                0,
                "{label} canary in the {node} data directory"
            );
            report(&format!(
                "journal-e5-wal-tail: {node} {label} canary in pg_wal segments: {}",
                matches(&container, needle, true)
            ));
        }
    }
}

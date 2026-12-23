//! Lagging or unreachable standby and full proof storage: incident with the
//! original manifest/deadlines; proofs are kept.
use crate::support::*;
use metrilark_ingestion::journal_lifecycle::{HookPoint, RoundOutcome};
use sqlx::Row;

const STANDBY_RECEIPTS: &str = "/var/lib/metrilark-readback";

#[tokio::test]
#[ignore]
async fn standby_lag_is_incident_with_the_original_deadline() {
    let admin = admin().await;
    let standby = standby_admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 20, 20).await;
    let pauser = standby.clone();
    // permille 50: standby confirmation 3 s, round 75 s.
    let (lifecycle, events) = lifecycle(scaled(50)).await;
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::BeforeDrop, move || {
        let pauser = pauser.clone();
        Box::pin(async move {
            sqlx::query("SELECT pg_wal_replay_pause()")
                .execute(&pauser)
                .await
                .expect("pause replay");
        })
    }));
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    assert_eq!(outcome, RoundOutcome::Unfinished("standby_unconfirmed"));
    let first = manifest(&admin, pair.operation_id).await.expect("manifest");
    sqlx::query("SELECT pg_wal_replay_resume()")
        .execute(&standby)
        .await
        .expect("resume");
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive again");
    assert!(matches!(outcome, RoundOutcome::Incident(_)), "{outcome:?}");
    let names = phase_names(&admin, pair.operation_id).await;
    assert!(
        names.contains(&"standby_readback:pass".to_owned())
            && names.contains(&"incident:fail".to_owned()),
        "{names:?}"
    );
    assert!(!names.iter().any(|n| n.starts_with("complete")));
    assert_eq!(
        manifest(&admin, pair.operation_id).await.expect("manifest"),
        first
    );
    assert!(incident_reasons(&events).contains(&"standby_unconfirmed"));
}

#[tokio::test]
#[ignore]
async fn unreachable_standby_is_incident_and_proofs_kept() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 20, 20).await;
    let (lifecycle, events) = lifecycle(scaled(50)).await;
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::BeforeStandbyReadback, || {
        Box::pin(async {
            assert!(docker(&["pause", &standby_container()]).status.success());
        })
    }));
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    let _ = docker(&["unpause", &standby_container()]);
    assert_eq!(outcome, RoundOutcome::Unfinished("standby_unconfirmed"));
    assert!(incident_reasons(&events).contains(&"standby_unconfirmed"));
    let row = sqlx::query("SELECT (SELECT count(*) FROM journal.readback_manifest WHERE operation_id = $1), (SELECT count(*) FROM journal.readback_inventory WHERE operation_id = $1), (SELECT count(*) FROM journal.readback_phase WHERE operation_id = $1 AND phase = 'incident')")
        .bind(pair.operation_id)
        .fetch_one(&admin)
        .await
        .expect("proofs");
    let (manifests, items, incidents): (i64, i64, i64) = (row.get(0), row.get(1), row.get(2));
    assert_eq!((manifests, incidents), (1, 1));
    assert!(items > 0);
    let receipt = exec(
        &primary_container(),
        "postgres",
        &[
            "test",
            "-s",
            &format!(
                "/var/lib/postgresql/metrilark-readback/{}.primary.slot_a.json",
                pair.operation_id
            ),
        ],
    );
    assert!(receipt.status.success(), "the primary receipt is kept");
}

#[tokio::test]
#[ignore]
async fn no_space_for_proofs_closes() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 20, 20).await;
    let standby = standby_container();
    // Fill the 1 MiB receipts tmpfs of the standby (dd stops at ENOSPC).
    let _ = exec(
        &standby,
        "postgres",
        &[
            "sh",
            "-c",
            &format!("dd if=/dev/zero of={STANDBY_RECEIPTS}/filler bs=4k count=1024 status=none"),
        ],
    );
    let (mut lifecycle, events) =
        lifecycle(metrilark_ingestion::journal_lifecycle::LifecycleTimings::PRODUCTION).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    assert_eq!(outcome, RoundOutcome::Unfinished("no_space"));
    assert!(incident_reasons(&events).contains(&"no_space"));
    let listing = String::from_utf8(exec(&standby, "postgres", &["ls", STANDBY_RECEIPTS]).stdout)
        .expect("ls");
    assert!(
        !listing.contains(&pair.operation_id.to_string()),
        "no partial receipt: {listing}"
    );
    assert!(
        exec(
            &standby,
            "postgres",
            &["rm", "-f", &format!("{STANDBY_RECEIPTS}/filler")]
        )
        .status
        .success()
    );
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive again");
    assert!(matches!(outcome, RoundOutcome::Incident(_)), "{outcome:?}");
    assert!(
        !phase_names(&admin, pair.operation_id)
            .await
            .iter()
            .any(|n| n.starts_with("complete"))
    );
}

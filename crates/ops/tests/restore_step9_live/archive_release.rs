//! Step 16 in a separate process, including loss of the control-plane
//! audit after the journal already resumed. Only disposable databases.
use super::super::super::worker::fault;
use super::*;
use metrilark_ops::restore::journal::mirror;

async fn command(name: &str, since: DateTime<Utc>, journal: &str, expected: &str) {
    use std::process::Stdio;
    // Lose the operator's final line, after PostgreSQL has accepted both
    // transactions. No change to either database or to the CLI is needed.
    let stdout = if expected == "output_failed" {
        Stdio::from(
            fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .unwrap(),
        )
    } else {
        Stdio::piped()
    };
    let output = timeout(
        Duration::from_secs(12),
        Operator::new("/usr/local/bin/metrilark")
            .uid(UID)
            .gid(UID)
            .current_dir("/")
            .kill_on_drop(true)
            .env_clear()
            .args([
                "restore",
                "run",
                "--step",
                "16",
                "--started-at",
                &since.to_rfc3339(),
            ])
            .env("METRILARK__ENV", "test")
            .env("METRILARK__FAILOVER_DB__DATABASE", name)
            .env("METRILARK__FAILOVER_DB__PASSWORD_FILE", AUDIT)
            .env(
                "METRILARK__JOURNAL_FAILOVER_DB__DATABASE",
                env::var("METRILARK_TEST_STEP9_DATABASE").unwrap(),
            )
            .env("METRILARK__JOURNAL_FAILOVER_DB__PORT", "5444")
            .env("METRILARK__JOURNAL_FAILOVER_DB__PASSWORD_FILE", journal)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
            .wait_with_output(),
    )
    .await
    .unwrap()
    .unwrap();
    let out = String::from_utf8_lossy(&output.stdout);
    let err = String::from_utf8_lossy(&output.stderr);
    for path in [AUDIT, journal] {
        let value = fs::read_to_string(path).unwrap();
        assert!(!out.contains(&value) && !err.contains(&value));
    }
    let summaries: Vec<_> = out
        .lines()
        .filter(|s| s.starts_with("restore step "))
        .collect();
    let codes: Vec<_> = err
        .lines()
        .filter(|s| s.len() < 100 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
        .collect();
    if expected.starts_with("restore step ") {
        assert!(output.status.success(), "{expected} got {codes:?}");
        assert_eq!(summaries, [expected]);
    } else {
        assert!(!output.status.success(), "expected {expected}");
        assert!(summaries.is_empty());
        assert_eq!(codes, [expected]);
    }
}

async fn pauses(admin: &PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT job FROM maintenance_pause ORDER BY job")
        .fetch_all(admin)
        .await
        .unwrap()
}

pub(super) async fn exercise(
    admin: &PgPool,
    cp: &Failover,
    since: DateTime<Utc>,
    name: &str,
    file: &str,
) {
    assert!(ordered_path() && name.starts_with("salt_rotator_billing_"));
    let journal = crate::archive_run::journal_pair().await;
    let initial = pauses(admin).await;
    let events = async || {
        sqlx::query_as::<_, (Uuid, Value)>("SELECT id,details FROM operator_event ORDER BY id")
            .fetch_all(admin)
            .await
            .unwrap()
    };
    let before = events().await;
    assert!(!mirror::maintenance_resumed(&journal).await.unwrap());
    command(
        name,
        since - chrono::Duration::seconds(1),
        file,
        "restore_incomplete",
    )
    .await;
    assert_eq!(pauses(admin).await, initial);
    assert!(!mirror::maintenance_resumed(&journal).await.unwrap());
    fault("stalled-resume").await;
    command(name, since, file, "journal_maint_resume_failed").await;
    fault("undo-stalled-resume").await;
    assert!(!mirror::maintenance_resumed(&journal).await.unwrap());
    assert_eq!(events().await, before);
    assert_eq!(pauses(admin).await, initial);
    // Refuse the last CP insert after the other database committed.
    execute(admin,"ALTER TABLE operator_event ADD CONSTRAINT fixture_lost_release CHECK (NOT (action='restore.run' AND details->>'step'='16')) NOT VALID").await;
    // First exercise a second failure during compensation. The command
    // must signal the split state, not report a successful rollback.
    fault("stalled-pause").await;
    command(name, since, file, "restore_journal_pause_unconfirmed").await;
    assert!(mirror::maintenance_resumed(&journal).await.unwrap());
    assert_eq!(pauses(admin).await, initial);
    assert_eq!(events().await, before);
    assert!(!cp.release_committed(since).await.unwrap());
    assert!(matches!(
        mirror::pause_maintenance(&journal, "fixture: skipped pause").await,
        Err(mirror::MirrorError::MaintenanceUnconfirmed)
    ));
    fault("undo-stalled-pause").await;
    assert!(mirror::maintenance_resumed(&journal).await.unwrap());
    assert!(
        mirror::pause_maintenance(&journal, "fixture: re-establish pause")
            .await
            .unwrap()
    );
    assert!(!mirror::maintenance_resumed(&journal).await.unwrap());
    // Repeat the same audit failure with compensation available.
    command(name, since, file, "restore_step_failed").await;
    execute(
        admin,
        "ALTER TABLE operator_event DROP CONSTRAINT fixture_lost_release",
    )
    .await;
    let reason: Option<String> =
        sqlx::query_scalar("SELECT maint_pause_reason FROM journal.journal_meta WHERE singleton")
            .fetch_one(&journal)
            .await
            .unwrap();
    assert_eq!(
        reason.as_deref(),
        Some("restore: step 16 commit unconfirmed")
    );
    assert!(!mirror::maintenance_resumed(&journal).await.unwrap());
    assert_eq!(pauses(admin).await, initial);
    assert_eq!(events().await, before);
    assert!(!cp.release_committed(since).await.unwrap());
    cp.require_verified(since).await.unwrap();
    command(name, since, file, "output_failed").await;
    assert!(cp.release_committed(since).await.unwrap());
    assert!(mirror::maintenance_resumed(&journal).await.unwrap());
    assert_eq!(pauses(admin).await, ["deletion_runner"]);
    assert_eq!(
        history(admin, "16").await,
        [
            json!({"started_at":since,"released":["all","reports"],"kept":["deletion_runner"],"journal_maint_resumed":true})
        ]
    );
    let committed = events().await;
    assert!(cp.require_verified(since).await.is_err());
    assert!(cp.begin_verify(since).await.is_err());
    assert_eq!(&committed[..before.len()], before);
    command(
        name,
        since,
        file,
        "restore step 16: released= kept= journal_maint_resumed=false",
    )
    .await;
    assert!(mirror::maintenance_resumed(&journal).await.unwrap());
    // An independent later pause is never removed by a retry.
    assert!(
        mirror::pause_maintenance(&journal, "fixture: subsequent pause")
            .await
            .unwrap()
    );
    command(name, since, file, "restore_journal_resume_unconfirmed").await;
    assert!(!mirror::maintenance_resumed(&journal).await.unwrap());
    assert_eq!(pauses(admin).await, ["deletion_runner"]);
    assert_eq!(events().await, committed);
    journal.close().await;
}

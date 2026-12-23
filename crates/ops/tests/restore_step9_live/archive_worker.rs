//! Only the external stand controller can change the disposable journal.
//! The diagnostic uses the same restricted login on every fresh connection.
use super::*;
use metrilark_ops::restore::journal::rollback::CursorLead;
use std::time::Duration;

pub(super) async fn fault(case: &str) {
    fs::write(format!("host-journal-{case}.ready"), b"").unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while !fs::exists(format!("host-journal-{case}.done")).unwrap() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("journal fixture");
}

pub(super) async fn exercise(
    cp: &Failover,
    admin: &PgPool,
    since: chrono::DateTime<chrono::Utc>,
    journal: &PgPool,
) {
    let events = async || {
        sqlx::query_as::<_, (Uuid, Value)>("SELECT id,details FROM operator_event ORDER BY id")
            .fetch_all(admin)
            .await
            .unwrap()
    };
    let before = events().await;
    let check =
        async |pool: &PgPool| Box::pin(cp.check_unchanged_journal(id(76), since, pool)).await;
    check(journal).await.expect("original held cut");
    assert!(
        Box::pin(cp.check_unchanged_journal(id(77), since, journal))
            .await
            .is_err()
    );
    let single = crate::archive_run::journal().await;
    assert!(check(&single).await.is_err());
    single.close().await;
    let leader = CursorLead::take(journal).await.unwrap();
    assert!(check(journal).await.is_err());
    leader.release().await;
    check(journal).await.expect("leader released");

    // Hold the cursor row, wait for the witness transaction to acquire
    // its snapshot, then change one of its independent inputs.
    let other = crate::archive_run::journal_pair().await;
    for fault in ["control", "history", "leader"] {
        let mut tx = other.begin().await.unwrap();
        sqlx::query("SELECT seq FROM journal.journal_cursor WHERE singleton FOR UPDATE")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let interfere = async {
            tokio::time::timeout(Duration::from_millis(850),async {
                loop{
                    let waiting:bool=sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))").fetch_one(&mut *tx).await.unwrap();
                    if waiting {break;}
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }).await.expect("cursor row locked by fixture");
            match fault {
                "control" => {
                    sqlx::query("UPDATE public.ledger_cursor SET seq=seq+1 WHERE epoch=1")
                        .execute(admin)
                        .await
                        .unwrap();
                }
                "history" => {
                    sqlx::query("INSERT INTO journal.ledger_position_history(dataset_id,activation_id,epoch,txid,seq,at) SELECT dataset_id,activation_id,epoch,txid,201,at FROM journal.ledger_position WHERE singleton").execute(&mut *tx).await.unwrap();
                }
                _ => {
                    let stopped:bool=sqlx::query_scalar("SELECT pg_terminate_backend(pid,500) FROM pg_locks WHERE locktype='advisory' AND classid=10601 AND objid=1 AND objsubid=2 AND granted").fetch_one(&mut *tx).await.unwrap();
                    assert!(stopped);
                }
            }
            tx.commit().await.unwrap();
        };
        let (reply, ()) = tokio::join!(Box::pin(check(journal)), Box::pin(interfere));
        assert!(reply.is_err(), "changed {fault} accepted");
        match fault {
            "control" => {
                sqlx::query("UPDATE public.ledger_cursor SET seq=seq-1 WHERE epoch=1")
                    .execute(admin)
                    .await
                    .unwrap();
            }
            "history" => {
                assert_eq!(
                    sqlx::query("DELETE FROM journal.ledger_position_history WHERE seq=201")
                        .execute(&other)
                        .await
                        .unwrap()
                        .rows_affected(),
                    1
                );
            }
            _ => {}
        }
        check(journal)
            .await
            .expect("fresh inspection after interruption");
    }
    other.close().await;

    for case in [
        "candidate",
        "volume",
        "cursor",
        "activation",
        "mirror",
        "history",
        "append",
    ] {
        fault(case).await;
        assert!(check(journal).await.is_err(), "{case}");
        fault(&format!("undo-{case}")).await;
        check(journal).await.expect("original journal restored");
    }
    let started = async |db: &PgPool| {
        sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
            "SELECT pg_catalog.pg_postmaster_start_time()",
        )
        .fetch_one(db)
        .await
        .unwrap()
    };
    let original = started(journal).await;
    journal.close().await;
    fault("restart").await;
    let fresh = crate::archive_run::journal_pair().await;
    assert_ne!(started(&fresh).await, original);
    // A real server is reachable, and the same login can hold the key.
    // The restarted server must invalidate the observation.
    let mut leader = CursorLead::take(&fresh).await.unwrap();
    assert_eq!(
        leader.facts().await.unwrap().cursor_position.unwrap().seq,
        202
    );
    leader.release().await;
    for _ in 0..2 {
        assert_eq!(
            check(&fresh).await.unwrap_err().0,
            "restore_gap_checkpoint_invalid"
        );
    }
    fresh.close().await;
    assert_eq!(events().await, before);
    assert!(cp.begin_verify(since).await.is_err());
    assert!(cp.release(since, false).await.is_err());
}

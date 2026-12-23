//! Exercise the real read-only worker check against two installed peers.
//! No changes to the operator log are allowed, even on a successful retry.
use super::*;
use metrilark_ops::restore::{
    cp_failover::ledger_gap::RegisteredArchive, journal::rollback::CursorLead,
};
use std::{os::unix::fs::PermissionsExt, time::Duration};

pub(super) async fn exercise(
    cp: &Failover,
    admin: &PgPool,
    since: chrono::DateTime<chrono::Utc>,
    journal: &PgPool,
    port: u16,
) {
    let clients = crate::archive_bucket::Clients::new(port);
    let peers = existing_nodes();
    let sources = RegisteredArchive {
        nodes: &peers,
        evidence: &clients.evidence,
        versions: &clients.versions,
        archive: &clients.archive,
    };
    let check =
        async || Box::pin(cp.check_registered_journal(id(76), since, journal, &sources)).await;
    let events = async || {
        sqlx::query_as::<_, (Uuid, Value)>("SELECT id,details FROM operator_event ORDER BY id")
            .fetch_all(admin)
            .await
            .unwrap()
    };
    let before = events().await;
    check()
        .await
        .expect("registered journal and original hosts");
    for (name, mode, expected) in [
        ("quiet-fault", "unreachable", "slot_b\n"),
        ("quiet-fault", "writer", "slot_b\n"),
        ("quiet-fault", "assignment", "slot_b\n"),
        ("quiet-fault", "restart-a", "slot_b\nslot_a\n"),
        ("quiet-fault", "restart-b", "slot_b\nslot_a\n"),
        ("cut-fault", "behind", "slot_b\n"),
        ("cut-fault", "replaced-b", "slot_b\nslot_a\n"),
        ("cut-fault", "replaced-a", "slot_b\nslot_a\n"),
    ] {
        fs::write("quiet-audit", b"").unwrap();
        fs::write(name, mode).unwrap();
        assert!(check().await.is_err(), "{mode}");
        assert_eq!(
            fs::read_to_string("quiet-audit").unwrap(),
            expected,
            "{mode}"
        );
        fs::remove_file("quiet-audit").unwrap();
        fs::remove_file(name).unwrap();
        if name == "cut-fault" {
            for slot in expected.lines() {
                fs::remove_file(format!("seen-{slot}")).unwrap();
            }
        }
    }
    let leader = CursorLead::take(journal).await.unwrap();
    assert!(check().await.is_err());
    leader.release().await;
    for fault in ["version", "disconnect"] {
        fs::write("compare-interrupt", fault).unwrap();
        assert!(check().await.is_err());
        assert_eq!(fs::read_to_string("compare-hit").unwrap(), fault);
        fs::remove_file("compare-hit").unwrap();
        if fault == "disconnect" {
            fs::rename("missing-standby", "store-standby").unwrap();
        }
    }

    let (key, details) = before
        .iter()
        .find(|(_, d)| d["step"] == "9.archive")
        .unwrap();
    let replace = async |d: &Value| {
        let changed = crate::pg_rows::replace_event_details(admin, *key, d).await;
        assert_eq!(changed, 1);
    };
    let path = origin::original_standby()
        .state_dir
        .join("ledger-registration/manifest.json");
    let saved = path.with_extension("prior");
    for host in [true, false] {
        fs::write("compare-interrupt", "rebind").unwrap();
        let interfere = async {
            while !fs::exists("compare-hit").unwrap() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            // Object reads must not monopolize the journal or either host.
            CursorLead::take(journal).await.unwrap().release().await;
            assert!(origin::original_node().store().lock().is_ok());
            assert!(origin::original_standby().store().lock().is_ok());
            if host {
                fs::rename(&path, &saved).unwrap();
                fs::write(&path, serde_json::to_vec(&Uuid::new_v4()).unwrap()).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
            } else {
                let mut other = details.clone();
                other["result"]["operation_id"] = json!(id(77));
                replace(&other).await;
            }
            fs::write("rebind-done", b"").unwrap();
        };
        let (reply, ()) = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(Box::pin(check()), Box::pin(interfere))
        })
        .await
        .unwrap();
        assert!(reply.is_err());
        if host {
            fs::rename(&saved, &path).unwrap();
        } else {
            replace(details).await;
        }
        for file in ["compare-hit", "rebind-done"] {
            fs::remove_file(file).unwrap();
        }
    }
    fs::write("worker-guard", b"").unwrap();
    Box::pin(origin::held_cut(
        &origin::original_node(),
        Box::pin(async { check().await.is_ok() }),
    ))
    .await;
    for fault in ["before-a", "after-b"] {
        fs::write("commit-drop", fault).unwrap();
        assert!(check().await.is_err());
        assert_eq!(fs::read_to_string("commit-hit").unwrap(), fault);
        fs::remove_file("commit-hit").unwrap();
        fs::remove_file("commit-drop").unwrap();
    }
    // The control transaction has committed, but both peers and the
    // leader must still be held. A late change invalidates this result.
    let other = crate::archive_run::journal_pair().await;
    for fault in [
        "control",
        "history",
        "writer",
        "restart-b",
        "restart-a",
        "unreachable",
    ] {
        fs::write("quiet-audit", b"").unwrap();
        fs::write("guard-block", b"committed").unwrap();
        let interfere = async {
            while !fs::exists("guard-ready").unwrap() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(CursorLead::take(&other).await.is_err());
            assert!(origin::original_node().store().lock().is_err());
            assert!(origin::original_standby().store().lock().is_err());
            if fault == "control" {
                let mut changed = details.clone();
                changed["result"]["operation_id"] = json!(id(77));
                replace(&changed).await;
            } else if fault == "history" {
                let changed=sqlx::query("INSERT INTO journal.ledger_position_history(dataset_id,activation_id,epoch,txid,seq,at) SELECT dataset_id,activation_id,epoch,txid,201,at FROM journal.ledger_position WHERE singleton").execute(&other).await.unwrap();
                assert_eq!(changed.rows_affected(), 1);
            } else {
                fs::write("quiet-fault", fault).unwrap();
            }
            assert_eq!(
                fs::read_to_string("quiet-audit").unwrap(),
                "slot_b\nslot_a\n"
            );
            fs::write("guard-release", b"").unwrap();
        };
        let (reply, ()) = tokio::time::timeout(Duration::from_secs(12), async {
            tokio::join!(Box::pin(check()), Box::pin(interfere))
        })
        .await
        .unwrap();
        assert!(reply.is_err(), "late change accepted");
        let after = if matches!(fault, "writer" | "unreachable") {
            "slot_b\n"
        } else {
            "slot_b\nslot_a\n"
        };
        assert_eq!(
            fs::read_to_string("quiet-audit").unwrap(),
            format!("slot_b\nslot_a\n{after}"),
            "{fault}"
        );
        fs::remove_file("quiet-audit").unwrap();
        if fault == "control" {
            replace(details).await;
        } else if fault == "history" {
            assert_eq!(
                sqlx::query("DELETE FROM journal.ledger_position_history WHERE seq=201")
                    .execute(&other)
                    .await
                    .unwrap()
                    .rows_affected(),
                1
            );
        } else {
            fs::remove_file("quiet-fault").unwrap();
        }
        for file in ["guard-ready", "guard-block", "guard-release"] {
            fs::remove_file(file).unwrap();
        }
    }
    other.close().await;
    fs::remove_file("worker-guard").unwrap();
    check()
        .await
        .expect("fresh attempt after releasing both locks");
    assert_eq!(events().await, before);
}

/// A verification retry has to reopen the same registration after replay.
/// A superseded attempt must not be able to reuse a successful read.
pub(super) async fn after_replay(
    cp: &Failover,
    admin: &PgPool,
    since: chrono::DateTime<chrono::Utc>,
    port: u16,
) -> metrilark_ops::restore::cp_failover::verify::Attempt {
    let clients = crate::archive_bucket::Clients::new(port);
    let peers = existing_nodes();
    let sources = RegisteredArchive {
        nodes: &peers,
        evidence: &clients.evidence,
        versions: &clients.versions,
        archive: &clients.archive,
    };
    let old = cp.begin_verify(since).await.unwrap();
    Box::pin(cp.check_verify_archive(&old, &sources))
        .await
        .expect("both registered copies after replay");
    let current = cp.begin_verify(since).await.unwrap();
    let events = async || {
        sqlx::query_as::<_, (Uuid, Value)>("SELECT id,details FROM operator_event ORDER BY id")
            .fetch_all(admin)
            .await
            .unwrap()
    };
    let before = events().await;
    assert!(
        Box::pin(cp.check_verify_archive(&old, &sources))
            .await
            .is_err()
    );
    let check = async || Box::pin(cp.check_verify_archive(&current, &sources)).await;
    for node in [origin::original_standby(), origin::original_node()] {
        let path = node.state_dir.join("ledger-registration/manifest.json");
        let saved = path.with_extension("verifying");
        fs::rename(&path, &saved).unwrap();
        let reply = Box::pin(check()).await;
        fs::rename(saved, path).unwrap();
        assert!(reply.is_err());
    }
    Box::pin(check())
        .await
        .expect("registration restored for the pending attempt");
    assert!(
        Box::pin(cp.compare_verify_archive(&old, &sources))
            .await
            .is_err()
    );
    let compare = async || Box::pin(cp.compare_verify_archive(&current, &sources)).await;
    assert!(
        compare().await.is_err(),
        "accepted a historical pair without the worker"
    );
    fs::write("host-recheck.ready", b"").unwrap();
    tokio::time::timeout(Duration::from_secs(12), async {
        while !fs::exists("host-recheck.done").unwrap() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    compare().await.expect("original independent observations");
    let hour = crate::fixture_hour(12);
    let at = async || {
        sqlx::query_as::<_, (i64,i64,i64)>(
        "SELECT txid,seq,(SELECT sum(units)::bigint FROM usage_ledger) FROM ledger_cursor WHERE epoch=1"
    ).fetch_one(admin).await.unwrap()
    };
    let unchanged = at().await;
    // The total, number of rows and cursor remain identical. Include a
    // change outside the journal hour to isolate the sealed archive check.
    let last = crate::fixture_hour(23) + chrono::Duration::days(1);
    for second in [11, 12] {
        let shift = async |delta: i64| {
            let modified =
                crate::pg_rows::move_ledger_units(admin, crate::fixture_hour(second), last, delta)
                    .await;
            assert_eq!(modified, 2);
            assert_eq!(at().await, unchanged);
        };
        shift(1).await;
        let result = compare().await;
        shift(-1).await;
        assert!(result.is_err(), "redistributed sealed usage accepted");
        fs::write("compare-interrupt", "during-compare").unwrap();
        let interfere = async {
            while !fs::exists("compare-hit").unwrap() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(comparison_active());
            if second == 12 {
                shift(1).await;
            }
            fs::write("rebind-done", b"").unwrap();
        };
        let (reply, ()) = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(Box::pin(compare()), Box::pin(interfere))
        })
        .await
        .unwrap();
        for file in ["compare-hit", "rebind-done"] {
            fs::remove_file(file).unwrap();
        }
        if second == 12 {
            shift(-1).await;
            assert!(reply.is_err(), "mid-read redistribution accepted");
        } else {
            reply.expect("pausing alone must not change the result");
        }
    }
    let gap = crate::pg_rows::insert_data_gap_id(admin, id(8), id(9), hour).await;
    assert_eq!(at().await, unchanged);
    let result = compare().await;
    assert_eq!(crate::pg_rows::delete_data_gap(admin, gap).await, 1);
    assert!(result.is_err(), "new exclusion accepted");
    let summary = compare()
        .await
        .expect("independent archive read for current attempt");
    assert_eq!(
        summary,
        json!({"archive_days":14,"sealed_rows":3,"analytics_checked":1})
    );
    assert_eq!(events().await, before);
    assert!(cp.require_verified(since).await.is_err());
    current
}

/// Exercise the registered readers on the rebuilt analytics tables. The
/// diagnostic is separate from the installed verifier's attempts.
pub(super) async fn ordered(
    cp: &Failover,
    admin: &PgPool,
    since: chrono::DateTime<chrono::Utc>,
    port: u16,
) {
    let clients = crate::archive_bucket::Clients::new(port);
    let peers = existing_nodes();
    let sources = RegisteredArchive {
        nodes: &peers,
        evidence: &clients.evidence,
        versions: &clients.versions,
        archive: &clients.archive,
    };
    let attempt = cp.begin_verify(since).await.unwrap();
    let compare = async || Box::pin(cp.compare_verify_archive(&attempt, &sources)).await;
    let events = async || {
        sqlx::query_as::<_, (Uuid, Value)>("SELECT id,details FROM operator_event ORDER BY id")
            .fetch_all(admin)
            .await
            .unwrap()
    };
    let before = events().await;
    super::worker::fault("ledger-drift").await;
    assert_eq!(compare().await.unwrap_err().0, "ledger_clickhouse_mismatch");
    super::worker::fault("ledger-repair").await;
    assert_eq!(
        compare().await.unwrap(),
        json!({"archive_days":14,"sealed_rows":3,"analytics_checked":1})
    );
    assert_eq!(events().await, before);
    assert!(cp.require_verified(since).await.is_err());
    let mut report = json!({"started_at":since,"verified":false,"checks":[{"check":"ledger","outcome":"unavailable"}]});
    cp.record_verify(attempt, &mut report).await.unwrap();
    assert!(cp.require_verified(since).await.is_err());
    assert!(cp.release(since, false).await.is_err());
}

//! Negative controls of the native actor: missing index/fork/segment,
//! substituted operation/digest/path, `..`, symlinks, foreign tablespace,
//! node and operation, primary tombstone with bytes or blocks, receipts.
use crate::support::*;
use metrilark_ingestion::journal_lifecycle::{HookPoint, LifecycleTimings, RoundOutcome};
use sqlx::{PgPool, Row};
use uuid::Uuid;

const CONFIG: &str = "/etc/metrilark/journal-readback.conf";

/// Stage and capture a pair as journal_maint (leader lock held), as the
/// lifecycle does before its first DETACH; leaves stay attached.
async fn captured(admin: &PgPool, maint: &PgPool) -> Pair {
    let pair = pair(admin, maint, 30, 30).await;
    let mut connection = maint.acquire().await.expect("maint");
    lead(&mut connection).await;
    for leaf in [pair.event_leaf, pair.business_leaf.expect("business")] {
        sqlx::query("SELECT journal.lifecycle_stage_leaf($1::bigint::oid)")
            .bind(leaf)
            .execute(&mut *connection)
            .await
            .expect("stage");
    }
    sqlx::query("SELECT 1 FROM journal.readback_capture($1, $2::bigint::oid, $3::bigint::oid)")
        .bind(pair.operation_id)
        .bind(pair.event_leaf)
        .bind(pair.business_leaf.expect("business"))
        .execute(&mut *connection)
        .await
        .expect("capture");
    end_lead(admin, connection).await;
    pair
}

async fn heap_main_path(admin: &PgPool, operation_id: Uuid) -> String {
    inventory(admin, operation_id)
        .await
        .into_iter()
        .find(|i| i.1 == "heap" && i.2 == "main")
        .expect("heap")
        .0
}

fn receipt_code(stdout: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(stdout)
        .ok()
        .and_then(|v| v["code"].as_str().map(str::to_owned))
        .unwrap_or_default()
}

#[tokio::test]
#[ignore]
async fn missing_index_fork_or_segment_fails() {
    let admin = admin().await;
    let maint = maint().await;
    let primary = primary_container();
    // An index the inventory does not know.
    let pair = captured(&admin, &maint).await;
    ddl(
        &admin,
        "CREATE INDEX e5_extra ON journal_part.dedup_event_key_detaching (organization_id)"
            .to_owned(),
    )
    .await
    .expect("index");
    let (code, stdout, _) = run_actor(&primary, "postgres", pair.operation_id, "pre-drop");
    assert_eq!(
        (code, receipt_code(&stdout).as_str()),
        (1, "catalog_mismatch")
    );
    cleanup_staged(&admin).await;
    // A fork and a segment on disk that the inventory does not list.
    for suffix in ["_init", ".1"] {
        let pair = captured(&admin, &maint).await;
        let path = format!(
            "{PGDATA}/{}{suffix}",
            heap_main_path(&admin, pair.operation_id).await
        );
        assert!(
            exec(&primary, "postgres", &["touch", &path])
                .status
                .success()
        );
        let (code, stdout, _) = run_actor(&primary, "postgres", pair.operation_id, "pre-drop");
        assert_eq!(
            (code, receipt_code(&stdout).as_str()),
            (1, "inventory_incomplete"),
            "{suffix}"
        );
        cleanup_staged(&admin).await;
        exec(&primary, "postgres", &["rm", "-f", &path]);
    }
}

#[tokio::test]
#[ignore]
async fn substituted_operation_digest_or_path_fails() {
    let admin = admin().await;
    let maint = maint().await;
    let primary = primary_container();
    let (code, _, stderr) = run_actor(&primary, "postgres", Uuid::from_u128(0xe5), "pre-drop");
    assert_eq!(code, 4, "unknown operation: {stderr}");
    assert!(stderr.contains("unknown_operation"));
    let pair = captured(&admin, &maint).await;
    sqlx::query("UPDATE journal.readback_inventory SET relfilenode = (relfilenode::bigint + 1)::oid WHERE operation_id = $1 AND item_no = 1")
        .bind(pair.operation_id)
        .execute(&admin)
        .await
        .expect("substitute a path");
    let (code, _, stderr) = run_actor(&primary, "postgres", pair.operation_id, "pre-drop");
    assert_eq!(code, 4);
    assert!(stderr.contains("manifest_digest"), "{stderr}");
    sqlx::query("UPDATE journal.readback_inventory SET relfilenode = (relfilenode::bigint - 1)::oid, tablespace_oid = 1664 WHERE operation_id = $1 AND item_no = 1")
        .bind(pair.operation_id)
        .execute(&admin)
        .await
        .expect("foreign tablespace");
    let (code, _, stderr) = run_actor(&primary, "postgres", pair.operation_id, "pre-drop");
    assert_eq!(code, 4);
    assert!(stderr.contains("foreign_tablespace"), "{stderr}");
    let witness = sqlx::query("SELECT count(*) FROM journal.readback_sql_witness($1)")
        .bind(pair.operation_id)
        .fetch_one(&maint)
        .await;
    assert!(
        witness
            .expect_err("SQL witness refuses a foreign tablespace")
            .to_string()
            .contains("foreign tablespace")
    );
    cleanup_staged(&admin).await;
}

fn swap_config(container: &str, text: &str) -> String {
    let original =
        String::from_utf8(exec(container, "root", &["cat", CONFIG]).stdout).expect("config");
    write_config(container, text);
    original
}

fn write_config(container: &str, text: &str) {
    let mut child = std::process::Command::new("docker")
        .args([
            "exec",
            "-i",
            "-u",
            "root",
            container,
            "sh",
            "-c",
            &format!("cat > {CONFIG} && chown postgres:postgres {CONFIG} && chmod 0600 {CONFIG}"),
        ])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("docker");
    use std::io::Write as _;
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(text.as_bytes())
        .expect("write");
    assert!(child.wait().expect("wait").success());
}

#[tokio::test]
#[ignore]
async fn dotdot_symlink_and_foreign_tablespace_fail() {
    let admin = admin().await;
    let maint = maint().await;
    let primary = primary_container();
    let pair = captured(&admin, &maint).await;
    let original = swap_config(&primary, "");
    let dotdot = original.replace(
        &format!("pgdata={PGDATA}"),
        "pgdata=/var/lib/postgresql/18/../18/docker",
    );
    write_config(&primary, &dotdot);
    let (code, _, stderr) = run_actor(&primary, "postgres", pair.operation_id, "pre-drop");
    assert_eq!(code, 3, "`..` in the registered path: {stderr}");
    assert!(
        exec(
            &primary,
            "postgres",
            &["ln", "-sfn", "18/docker", "/var/lib/postgresql/e5link"]
        )
        .status
        .success()
    );
    write_config(
        &primary,
        &original.replace(
            &format!("pgdata={PGDATA}"),
            "pgdata=/var/lib/postgresql/e5link",
        ),
    );
    let (code, _, stderr) = run_actor(&primary, "postgres", pair.operation_id, "pre-drop");
    assert_eq!(code, 4, "symlink component in PGDATA: {stderr}");
    assert!(stderr.contains("pgdata_path"), "{stderr}");
    write_config(&primary, &original);
    exec(
        &primary,
        "postgres",
        &["rm", "-f", "/var/lib/postgresql/e5link"],
    );
    cleanup_staged(&admin).await;
    // A symlink at a computed relation path is never an absence (post-DROP).
    let pair = pair_with(&admin, &maint, 30, 30, true, 1).await;
    let (admin2, op) = (admin.clone(), pair.operation_id);
    let (lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::AfterDropCommit, move || {
        let admin2 = admin2.clone();
        Box::pin(async move {
            let path = format!("{PGDATA}/{}_vm", heap_main_path(&admin2, op).await);
            assert!(
                exec(
                    &primary_container(),
                    "postgres",
                    &["ln", "-s", "/etc/hostname", &path]
                )
                .status
                .success()
            );
        })
    }));
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    assert!(matches!(outcome, RoundOutcome::Incident(_)), "{outcome:?}");
    assert!(
        incident_reasons(&events).contains(&"native_witness_failed"),
        "{:?}",
        incident_reasons(&events)
    );
    let record = sqlx::query("SELECT count(*) FROM journal.readback_phase WHERE operation_id = $1 AND phase = 'primary_readback' AND result = 'fail'")
        .bind(pair.operation_id)
        .fetch_one(&admin)
        .await
        .expect("record");
    assert_eq!(record.get::<i64, _>(0), 1);
    exec(
        &primary_container(),
        "postgres",
        &[
            "sh",
            "-c",
            &format!(
                "rm -f {PGDATA}/{}_vm",
                heap_main_path(&admin, pair.operation_id).await
            ),
        ],
    );
}

#[tokio::test]
#[ignore]
async fn foreign_node_or_operation_fails() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 20, 20).await;
    let (mut lifecycle, _) = lifecycle(LifecycleTimings::PRODUCTION).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    assert!(matches!(
        lifecycle.drive(pair.event_hour).await.expect("drive"),
        RoundOutcome::Complete { .. }
    ));
    let (primary, standby) = (primary_container(), standby_container());
    let (code, _, stderr) = run_actor(&primary, "postgres", pair.operation_id, "standby");
    assert_eq!(code, 4, "standby phase on the primary: {stderr}");
    let (code, _, stderr) = run_actor(&standby, "postgres", pair.operation_id, "tombstone");
    assert_eq!(code, 4, "primary phase on the standby: {stderr}");
    let original = swap_config(&standby, "");
    write_config(
        &standby,
        &original.replace("node_slot=slot_b", "node_slot=slot_a"),
    );
    let (code, _, stderr) = run_actor(&standby, "postgres", pair.operation_id, "standby");
    write_config(&standby, &original);
    assert_eq!(code, 4, "a standby claiming the active slot: {stderr}");
    let original = swap_config(&primary, "");
    let foreign = original
        .lines()
        .map(|line| {
            if line.starts_with("node_incarnation=") {
                "node_incarnation=00000000-0000-4000-8000-0000000000e5"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    write_config(&primary, &format!("{foreign}\n"));
    let (code, _, stderr) = run_actor(&primary, "postgres", pair.operation_id, "tombstone");
    write_config(&primary, &original);
    assert_eq!(code, 4, "another node incarnation: {stderr}");
    assert!(stderr.contains("not_the_primary"), "{stderr}");
}

#[tokio::test]
#[ignore]
async fn primary_tombstone_with_blocks_fails() {
    let admin = admin().await;
    let maint = maint().await;
    for (script, expected) in [
        ("fallocate -n -l 8192", "tombstone_blocks"),
        (
            "dd if=/dev/zero bs=8192 count=1 conv=notrunc status=none of=",
            "tombstone_bytes",
        ),
    ] {
        let pair = pair(&admin, &maint, 30, 30).await;
        let (admin2, op) = (admin.clone(), pair.operation_id);
        let (lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
        let mut lifecycle = lifecycle.with_hooks(on(HookPoint::AfterDropCommit, move || {
            let admin2 = admin2.clone();
            Box::pin(async move {
                let path = format!("{PGDATA}/{}", heap_main_path(&admin2, op).await);
                let command = if script.ends_with('=') {
                    format!("{script}{path}")
                } else {
                    format!("{script} {path}")
                };
                let out = exec(&primary_container(), "postgres", &["sh", "-c", &command]);
                assert!(
                    out.status.success(),
                    "{}",
                    String::from_utf8_lossy(&out.stderr)
                );
            })
        }));
        anchor_now(&mut lifecycle, &admin, &pair).await;
        let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
        assert!(matches!(outcome, RoundOutcome::Incident(_)), "{outcome:?}");
        let receipt = exec(
            &primary_container(),
            "postgres",
            &[
                "cat",
                &format!(
                    "/var/lib/postgresql/metrilark-readback/{}.primary.slot_a.json",
                    pair.operation_id
                ),
            ],
        );
        assert_eq!(receipt_code(&receipt.stdout), expected);
        assert!(
            incident_reasons(&events).contains(&"native_witness_failed")
                || incident_reasons(&events).contains(&"sql_witness_file_remains")
        );
        lifecycle.shutdown().await;
    }
}

#[tokio::test]
#[ignore]
async fn receipt_create_once_and_unwritable_by_other_uid() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 20, 20).await;
    let (mut lifecycle, _) = lifecycle(LifecycleTimings::PRODUCTION).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    assert!(matches!(
        lifecycle.drive(pair.event_hour).await.expect("drive"),
        RoundOutcome::Complete { .. }
    ));
    lifecycle.shutdown().await;
    let primary = primary_container();
    let dir = "/var/lib/postgresql/metrilark-readback";
    let file = format!("{dir}/{}.primary.slot_a.json", pair.operation_id);
    let stored = exec(&primary, "postgres", &["cat", &file]).stdout;
    // A repeated call returns the stored receipt, byte for byte.
    let (code, again, _) = run_actor(&primary, "postgres", pair.operation_id, "primary");
    assert_eq!((code, again), (0, stored.clone()));
    // Another UID (the maintenance path) can neither write nor replace it.
    let write = exec(
        &primary,
        "nobody",
        &["sh", "-c", &format!("echo forged > {file}")],
    );
    assert!(!write.status.success());
    let create = exec(
        &primary,
        "nobody",
        &["touch", &format!("{dir}/forged.json")],
    );
    assert!(!create.status.success());
    let (code, _, stderr) = run_actor(&primary, "nobody", pair.operation_id, "primary");
    assert_eq!(code, 3, "the actor refuses another euid: {stderr}");
    assert_eq!(exec(&primary, "postgres", &["cat", &file]).stdout, stored);
    // A receipt under the same name with another binding is a conflict.
    let other = captured(&admin, &maint).await;
    let forged = format!("{dir}/{}.pre-drop.slot_a.json", other.operation_id);
    assert!(
        exec(
            &primary,
            "postgres",
            &[
                "sh",
                "-c",
                &format!("printf '{{\"version\":1}}' > {forged}")
            ]
        )
        .status
        .success()
    );
    let (code, _, stderr) = run_actor(&primary, "postgres", other.operation_id, "pre-drop");
    assert_eq!(code, 6, "receipt conflict: {stderr}");
    cleanup_staged(&admin).await;
}

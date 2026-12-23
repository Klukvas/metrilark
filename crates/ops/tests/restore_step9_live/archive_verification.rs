//! Independent data and damage checks for the installed verifier.
use super::*;
#[path = "archive_registry.rs"]
mod registry;
#[path = "archive_release.rs"]
mod release;

// A successful attempt is superseded by a damaged reader profile.
// Restore access and obtain a fresh report before the actual release.
pub(in super::super) async fn verify(
    admin: &PgPool,
    cp: &Failover,
    since: DateTime<Utc>,
    name: &str,
    archive_port: u16,
) {
    let order:Vec<String>=sqlx::query_scalar("SELECT details->>'step' FROM operator_event WHERE action='restore.run' AND details->>'step' IN ('11a','12','13','14','15','16') ORDER BY id")
        .fetch_all(admin).await.unwrap();
    let mut expected = vec!["11a"];
    for (step, count) in [("12", 8), ("13", 5), ("14", 5)] {
        expected.extend(std::iter::repeat_n(step, count));
    }
    assert_eq!(order, expected);
    let salt: DateTime<Utc> = crate::pg_rows::passed_salt_check_at(admin, since).await;
    assert_eq!(history(admin, "3a").await.len(), 1);
    frozen_reference(admin).await;
    let entry = registry::prepare(admin).await;
    let journal = "/run/secrets/verify-journal";
    let builder = "/run/secrets/restore-builder";
    install(journal, &env::var("METRILARK_TEST_STEP9_PASSWORD").unwrap());
    let archive = Box::pin(copies::Archive::load(archive_port)).await;
    let reader = reader::Reader::operator(&env::current_dir().unwrap());
    let mut previous_rows = Vec::new();
    let mut loopback = None;
    let mut server = None;
    for case in [
        "verify",
        "invalid",
        "manifest",
        "swapped",
        "bad-list",
        "newer",
        "rewritten",
        "window",
        "shift",
        "extra-org",
        "swap-org",
        "during-org",
        "damage",
        "dimensions",
        "repair",
        "untrusted",
        "restore-access",
        "offline",
        "reconnected",
    ] {
        if case == "damage" {
            Box::pin(catch_up(cp)).await;
        }
        if matches!(case, "verify" | "damage" | "dimensions" | "repair") {
            super::super::worker::fault(case).await;
        }
        let connected = matches!(case, "restore-access" | "reconnected");
        let case = if case == "restore-access" {
            use std::os::unix::fs::PermissionsExt;
            Box::pin(super::super::pair::ordered(cp, admin, since, archive_port)).await;
            let rows = history(admin, "15").await;
            assert_eq!(rows.len(), previous_rows.len() + 2);
            assert_eq!(&rows[..previous_rows.len()], previous_rows);
            previous_rows = rows;
            fs::set_permissions(
                reader.home.0.join("nodes.json"),
                fs::Permissions::from_mode(0o444),
            )
            .unwrap();
            loopback = origin::preflight::Loopback::install(&reader.home.0);
            if let Some(link) = &loopback {
                server = Some(link.start().await);
            }
            "repair"
        } else if case == "reconnected" {
            // Restoring transport alone must not reinstate the last success.
            assert!(cp.require_verified(since).await.is_err());
            assert!(cp.prepare_release(since).await.is_err());
            "repair"
        } else {
            case
        };
        let offset = previous_rows.len();
        let mut child = Operator::new("/usr/local/bin/metrilark");
        child
            .uid(UID)
            .gid(UID)
            .current_dir("/")
            .kill_on_drop(true)
            .env_clear()
            .args([
                "restore",
                "verify",
                "--started-at",
                &since.to_rfc3339(),
                "--ch",
                "checkpoint-test",
            ]);
        if case == "untrusted" {
            use std::os::unix::fs::PermissionsExt;
            // Keep the correct identities and credentials, but lose the
            // guarantee that only the installer can change the profile.
            fs::set_permissions(
                reader.home.0.join("nodes.json"),
                fs::Permissions::from_mode(0o664),
            )
            .unwrap();
        }
        if matches!(case, "repair" | "untrusted" | "offline") {
            child
                .current_dir(&reader.home.0)
                .env("PATH", &reader.home.0);
        }
        let start = fixture_day().and_hms_opt(0, 0, 0).unwrap().and_utc();
        child
            .env("METRILARK__ENV", "test")
            .env("METRILARK__PROCESSING__STREAM", "main")
            .env(
                "METRILARK__CLICKHOUSE_BUILDER__URL",
                "http://127.0.0.1:8123",
            )
            .env("METRILARK__CLICKHOUSE_BUILDER__DATABASE", database())
            .env("METRILARK__CLICKHOUSE_BUILDER__PASSWORD_FILE", builder)
            .env(
                "METRILARK__JOURNAL_FAILOVER_DB__DATABASE",
                env::var("METRILARK_TEST_STEP9_DATABASE").unwrap(),
            )
            .env("METRILARK__JOURNAL_FAILOVER_DB__PORT", "5444")
            .env("METRILARK__JOURNAL_FAILOVER_DB__PASSWORD_FILE", journal)
            .env("METRILARK__RESTORE_CANARY__PROJECT_ID", id(8).to_string())
            .env(
                "METRILARK__RESTORE_CANARY__ENVIRONMENT_ID",
                id(56).to_string(),
            )
            .env("METRILARK__RESTORE_CANARY__STARTED_AT", start.to_rfc3339());
        for (section, path) in [("FAILOVER_DB", AUDIT), ("RESTORE_DB", CP)] {
            let prefix = format!("METRILARK__{section}__");
            child
                .env(format!("{prefix}DATABASE"), name)
                .env(format!("{prefix}PASSWORD_FILE"), path);
        }
        let (ready, barrier) = tokio::sync::oneshot::channel();
        // Reuse the valid backup set. Only the local node relay changes.
        let copy_case = if case == "offline" { "repair" } else { case };
        let copies = copies::Copies::start(
            &mut child,
            copy_case,
            archive.clone(),
            matches!(case, "shift" | "during-org").then_some(ready),
        );
        let stores = registry::Stores::start(&mut child, case, entry.clone());
        let socket = reader.home.0.join(reader::SOCKET);
        let parked = socket.with_extension("offline");
        if connected || case == "offline" {
            fs::File::create_new(reader::SESSION_CALLS).unwrap();
        }
        if case == "offline" {
            assert_eq!(previous_rows.last().unwrap()["verified"], true);
            if loopback.is_some() {
                origin::preflight::stop_loopback(server.take().unwrap()).await;
            } else {
                fs::rename(&socket, &parked).unwrap();
            }
        }
        let output = Box::pin(verify_child(&mut child, admin, case, barrier)).await;
        if connected || case == "offline" {
            let calls = fs::read(reader::SESSION_CALLS).unwrap();
            // A step 15 comparison has a separate closing read after
            // object and analytics I/O. Both sessions must reach the node.
            assert_eq!(calls.len(), if connected { 2 } else { 0 }, "{case}");
            fs::remove_file(reader::SESSION_CALLS).unwrap();
        }
        if case == "offline" {
            if let Some(link) = &loopback {
                server = Some(link.start().await);
            } else {
                fs::rename(&parked, &socket).unwrap();
            }
        }
        let out = String::from_utf8_lossy(&output.stdout);
        let err = String::from_utf8_lossy(&output.stderr);
        for path in [CP, AUDIT, journal, builder]
            .into_iter()
            .chain(registry::FILES)
        {
            let secret = fs::read_to_string(path).unwrap();
            assert!(!out.contains(&secret) && !err.contains(&secret));
        }
        let complete = case == "repair";
        let codes: Vec<_> = err
            .lines()
            .filter(|s| s.len() < 100 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
            .collect();
        let rows = history(admin, "15").await;
        assert_eq!(
            codes,
            if complete {
                vec![]
            } else {
                vec!["restore_incomplete"]
            },
            "status={} rows={} stack={} panic={}",
            output.status,
            rows.len(),
            err.contains("stack overflow"),
            err.contains("panicked")
        );
        let documents: Vec<Value> = out
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|row| row["checks"].is_array())
            .collect();
        let [report]: [Value; 1] = documents.try_into().unwrap();
        assert_eq!(output.status.success(), complete, "{case}");
        assert_eq!(report["verified"], complete, "{case}");
        assert_eq!(report.get("ledger_binding").is_some(), complete);
        assert_eq!(report["started_at"], json!(since));
        let checks = report["checks"].as_array().unwrap();
        assert_eq!(checks.len(), 10);
        assert_eq!(checks[1]["details"]["step_3a_at"], json!(salt));
        copies.check(&checks[0], copy_case, &out, &err);
        stores.check(checks, case);
        validate(checks, case, since, start);
        assert_eq!(rows.len(), offset + 2);
        assert_eq!(&rows[..offset], previous_rows);
        assert!(
            previous_rows
                .iter()
                .all(|r: &Value| r["attempt"] != report["attempt"])
        );
        previous_rows = rows;
        let rows = &previous_rows[offset..];
        assert_eq!(rows[0]["export_keys"], checks[2]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["pending"], true);
        assert_eq!(rows[0]["attempt"], report["attempt"]);
        assert_eq!(rows[1], report);
        if complete {
            cp.require_verified(since).await.unwrap();
            let prepared = cp.prepare_release(since).await.unwrap();
            assert!(!prepared.already_released());
            drop(prepared);
            let mut altered = report.clone();
            altered["checks"][6]["details"]["sealed_rows"] = json!(4);
            Box::pin(refuse_changed_report(admin, cp, since, &report, &altered)).await;
        } else {
            assert!(cp.require_verified(since).await.is_err());
            assert!(cp.prepare_release(since).await.is_err());
            if matches!(case, "untrusted" | "offline") {
                let mut stale = previous_rows[offset - 1].clone();
                assert_eq!(stale["verified"], true);
                stale["attempt"] = report["attempt"].clone();
                Box::pin(refuse_changed_report(admin, cp, since, &report, &stale)).await;
            }
        }
        assert!(history(admin, "16").await.is_empty());
        assert_eq!(
            crate::count(
                admin,
                "SELECT count(*) FROM maintenance_pause WHERE job IN ('all','reports')"
            )
            .await,
            2
        );
        verify_floors(admin).await;
        assert_eq!(gaps(admin).await.len(), 3);
    }
    assert_eq!(previous_rows.len(), 40);
    if let Some(server) = server {
        origin::preflight::stop_loopback(server).await;
        writeln!(
            std::io::stdout().lock(),
            "loopback OpenSSH Verify restart passed"
        )
        .unwrap();
    }
    Box::pin(release::exercise(admin, cp, since, name, journal)).await;
    assert_eq!(history(admin, "15").await, previous_rows);
    verify_floors(admin).await;
    assert_eq!(gaps(admin).await.len(), 3);
    for path in [journal, builder].into_iter().chain(registry::FILES) {
        fs::remove_file(path).unwrap();
    }
    writeln!(
        std::io::stdout().lock(),
        "ordered restore verified and released"
    )
    .unwrap();
}

// Only the disposable fixture owner can modify an existing audit row.
async fn refuse_changed_report(
    admin: &PgPool,
    cp: &Failover,
    since: DateTime<Utc>,
    original: &Value,
    bad: &Value,
) {
    let replace = async |old: &Value, new: &Value| {
        let changed = crate::pg_rows::replace_step15_result(admin, old, new).await;
        assert_eq!(changed, 1);
    };
    replace(original, bad).await;
    assert!(cp.require_verified(since).await.is_err());
    assert!(cp.prepare_release(since).await.is_err());
    assert!(cp.begin_verify(since).await.is_err());
    replace(bad, original).await;
}

// Only touch the empty organization created by this disposable fixture.
// Move its membership in the same transaction, with owner checks enabled.
async fn change_inventory(admin: &PgPool, case: &str, restore: bool) {
    let mut tx = admin.begin().await.unwrap();
    let extra = id(9717);
    let original = id(17);
    let swap = case != "extra-org";
    let (from, to) = if restore {
        (extra, original)
    } else {
        (original, extra)
    };
    let user = crate::pg_rows::unused_organization_owner(&mut tx, from).await;
    if swap || restore {
        let deleted = crate::pg_rows::delete_owner_membership(&mut tx, from, user).await;
        assert_eq!(deleted, 1);
    }
    if swap {
        let changed = crate::pg_rows::change_organization_id(&mut tx, from, to).await;
        assert_eq!(changed, 1);
    } else if restore {
        crate::pg_rows::delete_organization(&mut tx, extra).await;
    } else {
        crate::pg_rows::insert_unused_organization(&mut tx, extra, user).await;
    }
    if swap || !restore {
        crate::pg_rows::insert_owner_membership(&mut tx, to, user).await;
    }
    tx.commit().await.unwrap();
}

async fn verify_child(
    child: &mut Operator,
    admin: &PgPool,
    case: &str,
    barrier: tokio::sync::oneshot::Receiver<std::sync::mpsc::Sender<()>>,
) -> std::process::Output {
    let move_seal = async |hours: i32| {
        let changed = crate::pg_rows::shift_sealed_until(admin, hours).await;
        assert_eq!(changed, 1);
    };
    if case == "window" {
        move_seal(-1).await;
    }
    if matches!(case, "extra-org" | "swap-org") {
        Box::pin(change_inventory(admin, case, false)).await;
    }
    let interrupt = async {
        if matches!(case, "shift" | "during-org") {
            let resume = barrier.await.unwrap();
            if case == "shift" {
                move_seal(-1).await;
            } else {
                Box::pin(change_inventory(admin, case, false)).await;
            }
            resume.send(()).unwrap();
        }
    };
    let (result, ()) = timeout(Duration::from_secs(12), async {
        tokio::join!(child.output(), interrupt)
    })
    .await
    .unwrap();
    if matches!(case, "window" | "shift") {
        move_seal(1).await;
    }
    if matches!(case, "extra-org" | "swap-org" | "during-org") {
        Box::pin(change_inventory(admin, case, true)).await;
    }
    result.unwrap()
}

// The closed day has two /example pageviews and one signup in one
// browser visit. Build the expected dimensions without consulting ClickHouse.
async fn frozen_reference(admin: &PgPool) {
    let mut dimensions = vec![
        ("name", "pageview", 0),
        ("name", "signup", 1),
        ("path", "/example", 1),
        ("entry_path", "/example", 1),
        ("exit_path", "/example", 1),
        ("device_type", "unknown", 1),
    ];
    for dimension in [
        "browser",
        "os",
        "referrer_host",
        "referrer_source",
        "utm_source",
        "utm_medium",
        "utm_campaign",
        "utm_term",
        "utm_content",
    ] {
        dimensions.push((dimension, "", 1));
    }
    let digest = metrilark_processing::dim_hash_from_rows(
        dimensions
            .into_iter()
            .map(|(key, value, count)| (key.to_owned(), value.to_owned(), count)),
    );
    let day = fixture_day().pred_opt().unwrap();
    crate::pg_rows::insert_frozen_digest(admin, id(8), id(9), day, digest.as_slice()).await;
}

// Test-only stand-in for the day build following catch-up. The verifier
// never receives the write login or a connection to this session.
async fn catch_up(cp: &Failover) {
    use metrilark_processing::builder::{BuildDayRequest, newest_checkpoint_source, replace_day};
    let path = "/run/secrets/verify-catchup";
    let file = fs::symlink_metadata(path).unwrap();
    assert_eq!((file.uid(), file.mode() & 0o7777), (0, 0o400));
    let client = clickhouse::Client::default()
        .with_url("http://127.0.0.1:8123")
        .with_database(database())
        .with_user("catchup")
        .with_password(fs::read_to_string(path).unwrap());
    fs::remove_file(path).unwrap();
    let source = newest_checkpoint_source(&client, "main")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((source.epoch, source.seq), (1, 202));
    let request = BuildDayRequest {
        day: fixture_day(),
        rebuild: vec![(id(8), id(9)), (id(8), id(55)), (id(18), id(19))],
        source,
        registry: cp.registry_snapshot().await.unwrap(),
        invalidate_marker_first: false,
    };
    replace_day(&client, &request).await.unwrap();
}

fn validate(checks: &[Value], case: &str, since: DateTime<Utc>, start: DateTime<Utc>) {
    use metrilark_ops::restore::verify::Check;
    for (row, expected) in checks.iter().zip(Check::ALL) {
        assert_eq!(row["check"], expected.as_str());
    }
    assert_eq!(checks[1]["outcome"], "passed");
    assert_eq!(checks[2]["outcome"], "passed");
    let epoch = if case == "dimensions" {
        assert_eq!(checks[5]["code"], "epochs_disagree");
        2
    } else {
        assert_eq!(checks[5]["outcome"], "passed");
        1
    };
    assert_eq!(
        checks[5]["details"],
        json!({"journal_meta":1,"journal_cursor":1,
        "journal_ledger_position":1,"ledger_cursor":1,"clickhouse":epoch})
    );
    if case == "repair" {
        assert_eq!(
            checks[6]["details"],
            json!({"archive_days":14,"sealed_rows":3,"analytics_checked":1}),
            "{}",
            checks[6]
        );
        assert_eq!(checks[6]["outcome"], "passed");
    } else {
        assert_eq!(checks[6]["outcome"], "unavailable");
        assert_eq!(
            checks[6]["code"],
            match case {
                "offline" => "restore_journal_worker_unconfirmed",
                "damage" => "ledger_cut_position",
                "dimensions" => "ledger_cut_checkpoint",
                "window" => "ledger_archive_window",
                "extra-org" | "swap-org" => "ledger_organization_inventory",
                "shift" | "during-org" => "ledger_cut_changed",
                _ => "ledger_hourly_evidence_unavailable",
            },
            "{case}"
        );
    }
    let day = fixture_day();
    let previous = day.pred_opt().unwrap();
    let seed = since.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let agg = &checks[7];
    assert_eq!(agg["details"]["seed"], seed);
    assert_eq!(agg["details"]["checked"], 4);
    if matches!(case, "repair" | "untrusted" | "offline" | "dimensions") {
        assert_eq!(agg["outcome"], "passed", "{agg}");
    } else {
        assert_eq!(agg["code"], "agg_day_mismatch");
        let bad = agg["details"]["mismatched"].as_array().unwrap();
        if case == "damage" {
            assert_eq!(
                bad,
                &[json!({"project":id(8),"environment":id(9),"day":previous,"outcome":"mismatch"})]
            );
        } else {
            assert_eq!(bad.len(), 3);
            for (p, e) in [(8, 9), (8, 55), (18, 19)] {
                assert!(bad.contains(&json!({"project":id(p),"environment":id(e),"day":day,"outcome":"missing_stored"})));
            }
        }
    }
    let frozen = &checks[8];
    assert_eq!(frozen["details"]["seed"], seed);
    assert_eq!(frozen["details"]["checked"], 1);
    assert_eq!(frozen["details"]["dim_hash_not_compared"], json!([]));
    let probe = &checks[9];
    let begin = start.timestamp() / 3600;
    let end = since.timestamp() / 3600;
    assert_eq!(probe["details"]["hours_read"], end - begin);
    assert_eq!(probe["details"]["start_hour"], begin);
    assert_eq!(probe["details"]["end_hour_exclusive"], end);
    if matches!(case, "damage" | "dimensions") {
        let problem = if case == "damage" {
            "totals_differ"
        } else {
            "dim_hash_differs"
        };
        assert_eq!(frozen["code"], "frozen_digest_mismatch");
        assert_eq!(
            frozen["details"]["mismatched"],
            json!([{"project":id(8),"environment":id(9),"day":previous,"problem":problem}])
        );
    } else {
        assert_eq!(frozen["outcome"], "passed");
    }
    if case == "damage" {
        assert_eq!(probe["code"], "canary_mismatch");
        assert_eq!(probe["details"]["first_bad_hour"], begin);
        for field in ["events", "minutes_seen", "matching"] {
            assert_eq!(probe["details"][field], 59);
        }
    } else {
        assert_eq!(probe["outcome"], "passed");
    }
}

//! Exercise each installed step under a separate UID. Only load and
//! apply get an ephemeral writer login for the disposable database.
use super::*;
use std::os::unix::fs::chown;
use tokio::time::{Duration, timeout};

const UID: u32 = 22006;

pub(in super::super) async fn exercise(admin: &PgPool, op: Uuid, day: chrono::NaiveDate) {
    Box::pin(session(admin, op, day, Phase::Before)).await;
}

pub(in super::super) async fn load(admin: &PgPool, op: Uuid, day: chrono::NaiveDate) {
    Box::pin(session(admin, op, day, Phase::Load)).await;
}

pub(in super::super) async fn capture(admin: &PgPool, op: Uuid, day: chrono::NaiveDate) {
    Box::pin(session(admin, op, day, Phase::Capture)).await;
}

pub(in super::super) async fn apply(admin: &PgPool, op: Uuid, day: chrono::NaiveDate) {
    Box::pin(session(admin, op, day, Phase::Apply)).await;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Before,
    Load,
    Capture,
    Apply,
}

pub(in super::super) struct Installed {
    reader: reader::Reader,
    keys: Vec<(String, String)>,
    name: String,
    port: u16,
}

impl Installed {
    fn new(name: &str, mut keys: Vec<(String, String)>, port: u16) -> Self {
        assert!(name.starts_with("salt_rotator_billing_"));
        let reader = reader::Reader::operator(&env::current_dir().unwrap());
        let dir = &reader.home.0;
        for section in ["EVIDENCE", "SOURCE_LEDGER", "SOURCE"] {
            for field in ["ACCESS_KEY_ID", "SECRET_ACCESS_KEY"] {
                keys.push((
                    format!("{section}-{field}"),
                    Uuid::new_v4().simple().to_string(),
                ));
            }
        }
        for (file, value) in &keys {
            let path = dir.join(file);
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o400)
                .open(&path)
                .unwrap()
                .write_all(value.as_bytes())
                .unwrap();
            chown(path, Some(UID), Some(UID)).unwrap();
        }
        Self {
            reader,
            keys,
            name: name.to_owned(),
            port,
        }
    }

    fn command(&self) -> tokio::process::Command {
        let dir = &self.reader.home.0;
        let mut child = tokio::process::Command::new("/usr/local/bin/metrilark");
        child
            .uid(UID)
            .gid(UID)
            .current_dir(dir)
            .kill_on_drop(true)
            .env_clear()
            .env("PATH", dir)
            .env("METRILARK_TEST_PREFLIGHT_PARENT", "operator-only")
            .env("METRILARK__ENV", "test")
            .env("METRILARK__FAILOVER_DB__DATABASE", &self.name)
            .env("METRILARK__FAILOVER_DB__PASSWORD_FILE", dir.join("cp"));
        for section in ["EVIDENCE", "SOURCE_LEDGER", "SOURCE"] {
            let prefix = format!("METRILARK__BACKUP_{section}__");
            let port = self.port;
            child
                .env(
                    format!("{prefix}ENDPOINT"),
                    format!("http://127.0.0.1:{port}"),
                )
                .env(format!("{prefix}BUCKET"), "restore")
                .env(format!("{prefix}REGION"), "us-east-1");
            for field in ["ACCESS_KEY_ID", "SECRET_ACCESS_KEY"] {
                child.env(
                    format!("{prefix}{field}__FILE"),
                    dir.join(format!("{section}-{field}")),
                );
            }
        }
        child
    }

    pub(in super::super) async fn open_audit(db: &PgPool, port: u16) -> Self {
        let name = crate::variable("DATABASE").unwrap();
        assert!(name.starts_with("salt_rotator_billing_"));
        let password = Uuid::new_v4().simple().to_string();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "ALTER ROLE cp_failover PASSWORD '{password}'"
        )))
        .execute(db)
        .await
        .unwrap();
        Self::audit(&name, &password, port)
    }

    pub(in super::super) fn audit(name: &str, password: &str, port: u16) -> Self {
        Self::new(name, vec![("cp".to_owned(), password.to_owned())], port)
    }

    pub(in super::super) async fn hours(&self, op: Uuid, expected: Option<&Value>) {
        let report = expected.map(|hours| json!({"operation_id": op, "hours": hours}));
        self.audit_command(op, "status", "--check-hours", report)
            .await;
    }

    pub(in super::super) async fn pin_archive(&self, op: Uuid, accepted: bool) {
        let report = accepted.then(|| json!({"operation_id": op, "archive_pinned": true}));
        self.audit_command(op, "run", "--pin-archive", report).await;
    }

    pub(in super::super) async fn collect_hours(&self, op: Uuid, accepted: bool) {
        let report = accepted.then(|| json!({"operation_id": op, "hours_collected": true}));
        self.audit_command(op, "run", "--collect-hours", report)
            .await;
    }

    pub(in super::super) async fn audit_loopback(
        &self,
        operation: Uuid,
        refuse: impl AsyncFn(Uuid),
        events: impl AsyncFn() -> Vec<(Uuid, Value)>,
    ) -> Option<tokio::process::Child> {
        let run = async |op: Uuid, _: &str| refuse(op).await;
        Box::pin(start_loopback(
            &self.reader.home.0,
            false,
            operation,
            run,
            events,
        ))
        .await
    }

    async fn audit_command(&self, op: Uuid, action: &str, flag: &str, expected: Option<Value>) {
        let dir = &self.reader.home.0;
        for key in ["journal", "writer"] {
            assert!(!dir.join(key).try_exists().unwrap());
        }
        let mut child = self.command();
        child.args([
            "restore",
            action,
            "--step",
            "9",
            "--operation",
            &op.to_string(),
            flag,
        ]);
        let output = timeout(Duration::from_secs(16), child.output())
            .await
            .unwrap()
            .unwrap();
        let out = String::from_utf8_lossy(&output.stdout);
        let err = String::from_utf8_lossy(&output.stderr);
        for (_, v) in &self.keys {
            assert!(!out.contains(v) && !err.contains(v));
        }
        let codes: Vec<_> = err
            .lines()
            .filter(|s| s.len() < 100 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
            .collect();
        if let Some(report_expected) = expected {
            assert!(output.status.success(), "{flag} check: {codes:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report, report_expected);
        } else {
            assert!(!output.status.success());
            assert!(out.trim().is_empty(), "unexpected output for {flag}");
            assert!(
                matches!(
                    codes.as_slice(),
                    ["restore_gap_checkpoint_invalid" | "restore_gap_evidence_unavailable"]
                ),
                "{flag} refusal: {codes:?}"
            );
        }
    }
}

async fn session(admin: &PgPool, op: Uuid, day: chrono::NaiveDate, phase: Phase) {
    let writing = matches!(phase, Phase::Load | Phase::Apply);
    let name = crate::variable("DATABASE").unwrap();
    assert!(name.starts_with("salt_rotator_billing_"));
    assert_eq!(op, id(76));
    let password = Uuid::new_v4().simple().to_string();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "ALTER ROLE cp_failover PASSWORD '{password}'"
    )))
    .execute(admin)
    .await
    .unwrap();
    let journal = env::var("METRILARK_TEST_STEP9_PASSWORD").unwrap();
    let mut keys = vec![
        ("cp".to_string(), password),
        ("journal".to_string(), journal),
    ];
    if writing {
        let writer = Uuid::new_v4().simple().to_string();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "ALTER ROLE cp_restore PASSWORD '{writer}'"
        )))
        .execute(admin)
        .await
        .unwrap();
        keys.push(("writer".to_owned(), writer));
    }
    let port = env::var(crate::archive_run::PORT).unwrap().parse().unwrap();
    let installed = Installed::new(&name, keys, port);
    let dir = &installed.reader.home.0;
    let events = async || {
        sqlx::query_as::<_, (Uuid, Value)>("SELECT id,details FROM operator_event ORDER BY id")
            .fetch_all(admin)
            .await
            .unwrap()
    };
    let before = events().await;
    let run = async |operation: Uuid, case: &str| {
        let write =
            phase != Phase::Before || case.starts_with("before-") || case.starts_with("write-ssh-");
        let mut child = installed.command();
        child
            .args([
                "restore",
                if write { "run" } else { "status" },
                "--step",
                "9",
                "--operation",
                &operation.to_string(),
                if phase == Phase::Apply {
                    "--apply-only"
                } else if phase == Phase::Capture {
                    "--capture-only"
                } else if writing {
                    "--load-only"
                } else if write {
                    "--before-only"
                } else {
                    "--check-source"
                },
            ])
            .env(
                "METRILARK__JOURNAL_FAILOVER_DB__DATABASE",
                env::var("METRILARK_TEST_STEP9_DATABASE").unwrap(),
            )
            .env(
                "METRILARK__JOURNAL_FAILOVER_DB__PASSWORD_FILE",
                dir.join("journal"),
            )
            .env("METRILARK__JOURNAL_FAILOVER_DB__PORT", "5444")
            .env("METRILARK__JOURNAL_FAILOVER_DB__MAX_CONNECTIONS", "3");
        if writing {
            let database = if case == "wrong-db" {
                "different_fixture"
            } else {
                name.as_str()
            };
            child
                .env("METRILARK__RESTORE_DB__DATABASE", database)
                .env("METRILARK__RESTORE_DB__PASSWORD_FILE", dir.join("writer"));
        }
        let output = timeout(Duration::from_secs(16), child.output())
            .await
            .unwrap()
            .unwrap();
        let out = String::from_utf8_lossy(&output.stdout);
        let err = String::from_utf8_lossy(&output.stderr);
        for (_, v) in &installed.keys {
            assert!(!out.contains(v) && !err.contains(v));
        }
        let codes: Vec<_> = err
            .lines()
            .filter(|s| s.len() < 100 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
            .collect();
        let reports: Vec<_> = out
            .lines()
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .filter(|v| v.get("source_checked").is_some() || v.get("stage").is_some())
            .collect();
        if case == "applied-retry" {
            assert!(output.status.success(), "applied retry: {codes:?}");
            assert_eq!(reports, [json!({"stage":"applied","operation_id":op})]);
        } else if case == "captured-retry" {
            assert!(output.status.success(), "captured retry: {codes:?}");
            assert_eq!(reports, [json!({"stage":"captured","operation_id":op})]);
        } else if case == "loaded-retry" {
            assert!(output.status.success(), "loaded retry: {codes:?}");
            assert_eq!(reports, [json!({"stage":"loaded","operation_id":op})]);
        } else if case == "before-retry" {
            assert!(output.status.success(), "retry: {codes:?}");
            assert_eq!(reports, [json!({"stage":"before","operation_id":op})]);
        } else if case == "valid" {
            assert!(output.status.success(), "preflight {case}: {codes:?}");
            assert_eq!(reports, [json!({"source_checked":true,"operation_id":op})]);
        } else {
            assert!(!output.status.success(), "{case}");
            assert!(reports.is_empty());
            assert!(
                matches!(
                    codes.as_slice(),
                    ["restore_gap_checkpoint_invalid" | "restore_gap_evidence_unavailable"]
                ),
                "{case} {codes:?}"
            );
        }
        if phase == Phase::Apply {
            return;
        }
        if phase != Phase::Before {
            no_corrections(admin).await;
        } else if matches!(
            case,
            "before-after-a" | "before-retry" | "already-started" | "write-ssh-stopped"
        ) {
            let after = events().await;
            assert_eq!(after.len(), before.len() + 1, "{case} {codes:?}");
            assert!(before.iter().all(|row| after.contains(row)));
            assert_eq!(checkpoints(admin).await, 1);
        } else {
            assert_eq!(events().await, before);
        }
    };
    // With OpenSSH enabled, leave the real client installed through the
    // writes, both lost acknowledgements and the successful retry.
    let server = Box::pin(start_loopback(
        dir,
        phase == Phase::Before,
        op,
        &run,
        &events,
    ))
    .await;
    match phase {
        Phase::Apply => Box::pin(check_apply(admin, op, &run, &events)).await,
        Phase::Capture => {
            assert!(!dir.join("writer").exists());
            Box::pin(check_capture(admin, op, &run, &events)).await;
        }
        Phase::Load => Box::pin(check_load(admin, op, day, &run, &events)).await,
        Phase::Before => Box::pin(check_before(admin, op, day, &run, &events)).await,
    }
    if let Some(server) = server {
        let committed = events().await;
        stop_loopback(server).await;
        run(op, "write-ssh-stopped").await;
        assert_eq!(events().await, committed);
        writeln!(
            std::io::stdout().lock(),
            "loopback OpenSSH {phase:?} passed"
        )
        .unwrap();
    }
    if writing {
        crate::login(admin, "cp_restore").await.close().await;
    }
    crate::login(admin, "cp_failover").await.close().await;
}

pub(in super::super) async fn stop_loopback(mut server: tokio::process::Child) {
    assert!(server.try_wait().unwrap().is_none());
    server.kill().await.unwrap();
    fs::remove_file("/usr/local/bin/preflight-keys/server.pid").unwrap();
}

// Keep the installed client and both pins in place when only the
// disposable server goes offline. No key is created during a restart.
pub(in super::super) struct Loopback<'a> {
    dir: &'a std::path::Path,
    keys: &'static std::path::Path,
}

impl<'a> Loopback<'a> {
    pub(in super::super) fn install(dir: &'a std::path::Path) -> Option<Self> {
        let keys = std::path::Path::new("/usr/local/bin/preflight-keys");
        if !keys.try_exists().unwrap() {
            return None;
        }
        // Only the opt-in disposable runner installs this root-only directory.
        for entry in fs::read_dir("/sys/class/net").unwrap() {
            let interface = entry.unwrap();
            if interface.file_name() != "lo" {
                let flags = fs::read_to_string(interface.path().join("flags")).unwrap();
                assert_eq!(
                    u32::from_str_radix(flags.trim().trim_start_matches("0x"), 16).unwrap() & 1,
                    0
                );
            }
        }
        assert!(fs::exists("/sys/class/net/lo").unwrap());
        assert_eq!(fs::metadata(keys).unwrap().uid(), 0);
        assert_eq!(fs::metadata(keys).unwrap().mode() & 0o777, 0o700);
        fs::rename(dir.join("ssh"), dir.join("relay")).unwrap();
        fs::copy("/usr/bin/ssh", dir.join("ssh")).unwrap();
        let private = dir.join("operator-node-key");
        fs::copy(keys.join("operator"), &private).unwrap();
        chown(private, Some(UID), Some(UID)).unwrap();
        let installed = Self { dir, keys };
        installed.pin("slot_a", 1, "host.pub");
        installed.pin("slot_b", 2, "host.pub");
        assert!(!keys.join("server.pid").try_exists().unwrap());
        Some(installed)
    }

    fn pin(&self, slot: &str, incarnation: u128, name: &str) {
        let path = self
            .dir
            .join("known_hosts")
            .join(format!("{slot}-{}", id(incarnation)));
        let key = fs::read_to_string(self.keys.join(name)).unwrap();
        fs::write(path, format!("127.0.0.1 {key}")).unwrap();
    }

    pub(in super::super) async fn start(&self) -> tokio::process::Child {
        let keys = self.keys;
        let pid = keys.join("server.pid");
        assert!(!pid.try_exists().unwrap());
        let mut server = tokio::process::Command::new("/usr/sbin/sshd")
            .env_clear()
            .args(["-D", "-e", "-f"])
            .arg(keys.join("sshd_config"))
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let expected = server.id().unwrap().to_string();
        timeout(Duration::from_secs(3), async {
            loop {
                assert!(server.try_wait().unwrap().is_none());
                if fs::read_to_string(&pid).is_ok_and(|value| value.trim() == expected) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        server
    }
}

async fn start_loopback(
    dir: &std::path::Path,
    check_source: bool,
    op: Uuid,
    run: impl AsyncFn(Uuid, &str),
    events: impl AsyncFn() -> Vec<(Uuid, Value)>,
) -> Option<tokio::process::Child> {
    let installed = Loopback::install(dir)?;
    let before = events().await;
    let actor_log = || {
        fs::exists("calls")
            .unwrap()
            .then(|| fs::read("calls").unwrap())
    };
    let calls = actor_log();
    fs::write("fault", "normal").unwrap();
    if check_source {
        run(op, "ssh-offline").await;
    }
    run(op, "write-ssh-offline").await;
    assert_eq!(events().await, before);
    assert_eq!(actor_log(), calls);
    let server = installed.start().await;
    if check_source {
        run(op, "valid").await;
    }
    for (slot, incarnation, case) in [
        ("slot_a", 1, "ssh-wrong-primary-key"),
        ("slot_b", 2, "ssh-wrong-standby-key"),
    ] {
        installed.pin(slot, incarnation, "operator.pub");
        if check_source {
            run(op, case).await;
        }
        run(op, &format!("write-{case}")).await;
        installed.pin(slot, incarnation, "host.pub");
        assert_eq!(events().await, before);
        assert_eq!(actor_log(), calls);
    }
    if check_source {
        run(op, "valid").await;
        writeln!(
            std::io::stdout().lock(),
            "loopback OpenSSH preflight passed"
        )
        .unwrap();
    }
    Some(server)
}

async fn check_apply(
    admin: &PgPool,
    op: Uuid,
    run: impl AsyncFn(Uuid, &str),
    events: impl AsyncFn() -> Vec<(Uuid, Value)>,
) {
    let adjustments = async || {
        let rows: Vec<Uuid> = sqlx::query_scalar(
            "SELECT adjustment_id FROM ledger_restore_gap_operation ORDER BY adjustment_id",
        )
        .fetch_all(admin)
        .await
        .unwrap();
        let actual: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM usage_adjustment WHERE reason='restore_gap' ORDER BY id",
        )
        .fetch_all(admin)
        .await
        .unwrap();
        assert_eq!(rows, actual);
        rows
    };
    let before = events().await;
    let prefix = adjustments().await;
    assert_eq!(prefix.len(), 1);
    assert_eq!(checkpoints(admin).await, 3);
    let calls = fs::read("calls").unwrap();
    run(op, "wrong-db").await;
    run(id(977), "wrong-operation").await;
    assert_eq!(fs::read("calls").unwrap(), calls);
    fs::write("fault", "Prepare-exit").unwrap();
    run(op, "prepare-exit").await;
    // Keep the accepted first row and change only the missing adjustment.
    let bytes = fs::read("prepare.frame").unwrap();
    let end = 4 + u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
    let mut rows: Vec<GapCorrection> = serde_json::from_slice(&bytes[end + 4..]).unwrap();
    assert_eq!(rows.len(), 2);
    rows[1].units += 1;
    rows[1].source_units += 1;
    let mut altered = bytes[..end].to_vec();
    frame(&mut altered, &rows);
    fs::write("prepare.frame", altered).unwrap();
    fs::write("fault", "apply").unwrap();
    run(op, "different-batch").await;
    fs::write("prepare.frame", bytes).unwrap();
    assert_eq!(events().await, before);
    assert_eq!(adjustments().await, prefix);

    fs::write("worker-guard", b"").unwrap();
    let lose = async |point: &str| {
        fs::write("fault", format!("Prepare-guard-{point}")).unwrap();
        run(op, point).await;
        assert_eq!(fs::read_to_string("commit-hit").unwrap(), point);
        fs::remove_file("commit-hit").unwrap();
        fs::remove_file("commit-drop").unwrap();
    };
    // Two per-row checks and a final helper check precede COMMIT.
    lose("apply-before-b").await;
    let complete = adjustments().await;
    assert_eq!(complete.len(), 2);
    assert!(complete.contains(&prefix[0]));
    assert_eq!(checkpoints(admin).await, 3);
    let partial = events().await;
    assert_eq!(partial.len(), before.len() + 1);
    assert!(before.iter().all(|row| partial.contains(row)));
    lose("apply-after-a").await;
    fs::remove_file("worker-guard").unwrap();
    assert_eq!(checkpoints(admin).await, 4);
    let committed = events().await;
    assert_eq!(committed.len(), partial.len() + 1);
    assert!(partial.iter().all(|row| committed.contains(row)));
    fs::write("fault", "apply-retry").unwrap();
    run(op, "applied-retry").await;
    assert_eq!(adjustments().await, complete);
    assert_eq!(events().await, committed);
    writeln!(std::io::stdout().lock(), "installed apply retry passed").unwrap();
}

async fn check_capture(
    admin: &PgPool,
    op: Uuid,
    run: impl AsyncFn(Uuid, &str),
    events: impl AsyncFn() -> Vec<(Uuid, Value)>,
) {
    let before = events().await;
    assert!(!fs::exists("seal.json").unwrap());
    assert_eq!(checkpoints(admin).await, 2);
    let calls = fs::read_to_string("calls").unwrap();
    let gap_count = |name: &str| {
        fs::read_to_string("calls")
            .unwrap()
            .lines()
            .filter(|s| *s == name)
            .count()
    };
    let previous = gap_count("Gap");
    let (key, original) = before
        .iter()
        .find(|(_, d)| d["helper"] == "ledger_archive_load")
        .unwrap();
    let mut changed = original.clone();
    changed["usage_projection"] = json!("0".repeat(64));
    let replace = async |details: &Value| {
        let result = sqlx::query("UPDATE operator_event SET details=$1 WHERE id=$2")
            .bind(details)
            .bind(key)
            .execute(admin)
            .await
            .unwrap();
        assert_eq!(result.rows_affected(), 1);
    };
    run(id(977), "wrong-operation").await;
    assert_eq!(fs::read_to_string("calls").unwrap(), calls);
    fs::write("fault", "capture").unwrap();
    replace(&changed).await;
    run(op, "unconfirmed-day").await;
    replace(original).await;
    assert_eq!(gap_count("Gap"), previous);
    assert_eq!(events().await, before);
    fs::write("worker-guard", b"").unwrap();
    for (mode, point) in [
        ("Gap-guard-before-b", Some("before-b")),
        ("Gap-exit", None),
        ("Gap-guard-after-a", Some("after-a")),
    ] {
        fs::write("fault", mode).unwrap();
        run(op, mode).await;
        if let Some(point) = point {
            assert_eq!(fs::read_to_string("commit-hit").unwrap(), point);
            fs::remove_file("commit-hit").unwrap();
            fs::remove_file("commit-drop").unwrap();
        }
        if point != Some("after-a") {
            assert_eq!(events().await, before);
        }
    }
    fs::remove_file("worker-guard").unwrap();
    let committed = events().await;
    assert_eq!(checkpoints(admin).await, 3);
    assert_eq!(committed.len(), before.len() + 1);
    assert!(before.iter().all(|row| committed.contains(row)));
    assert_eq!(gap_count("Gap"), previous + 3);
    let replayed = gap_count("Replay");
    fs::write("fault", "capture-retry").unwrap();
    let bytes = fs::read("gap.frame").unwrap();
    let value: Value = serde_json::from_slice(&bytes[4..]).unwrap();
    for wrong_receipt in [true, false] {
        let mut receipt: seed::Receipt = serde_json::from_value(value["receipt"].clone()).unwrap();
        let mut corrections = value["corrections"].clone();
        if wrong_receipt {
            receipt.receipt_id = id(979);
        } else {
            corrections["sha256"] = json!(vec![19u8; 32]);
        }
        let mut altered = Vec::new();
        frame(
            &mut altered,
            &Captured {
                step: "Gap",
                receipt,
                corrections,
            },
        );
        fs::write("gap.frame", altered).unwrap();
        run(
            op,
            if wrong_receipt {
                "different-receipt"
            } else {
                "different-adjustments"
            },
        )
        .await;
        assert_eq!(events().await, committed);
    }
    fs::write("gap.frame", bytes).unwrap();
    run(op, "captured-retry").await;
    assert_eq!(events().await, committed);
    assert_eq!(gap_count("Gap"), previous + 3);
    assert_eq!(gap_count("Replay"), replayed + 3);

    writeln!(std::io::stdout().lock(), "installed capture retry passed").unwrap();
}

async fn check_load(
    admin: &PgPool,
    op: Uuid,
    day: chrono::NaiveDate,
    run: impl AsyncFn(Uuid, &str),
    events: impl AsyncFn() -> Vec<(Uuid, Value)>,
) {
    let before = events().await;
    assert!(!fs::exists("seal.json").unwrap());
    let ledger = async || {
        sqlx::query_scalar::<_, Value>(
            "SELECT to_jsonb(u) FROM usage_ledger u ORDER BY to_jsonb(u)",
        )
        .fetch_all(admin)
        .await
        .unwrap()
    };
    let days = async || {
        count(
            admin,
            "SELECT count(*) FROM operator_event WHERE details->>'helper'='ledger_archive_load'",
        )
        .await
    };
    assert_eq!(days().await, 1);
    assert_eq!(checkpoints(admin).await, 1);
    let prefix = ledger().await;
    let calls = fs::read("calls").unwrap();
    run(op, "wrong-db").await;
    run(id(977), "wrong-operation").await;
    assert_eq!(fs::read("calls").unwrap(), calls);
    fs::write("fault", "Reopen-cut").unwrap();
    run(op, "short-reopen").await;
    fs::write("fault", "load").unwrap();
    fs::write(
        "compare-target",
        metrilark_metering::archive::object_key(day),
    )
    .unwrap();
    fs::write("compare-interrupt", "version").unwrap();
    run(op, "wrong-version").await;
    assert_eq!(fs::read("compare-hit").unwrap(), b"version");
    fs::remove_file("compare-hit").unwrap();
    fs::remove_file("compare-target").unwrap();
    assert_eq!(events().await, before);
    assert_eq!(ledger().await, prefix);
    // A matching row count alone cannot identify the committed prefix.
    let (first, original) = before
        .iter()
        .find(|(_, details)| details["helper"] == "ledger_archive_load")
        .unwrap();
    let mut changed = original.clone();
    changed["sha256"] = json!("0".repeat(64));
    let replace = async |details: &Value| {
        let result = sqlx::query("UPDATE operator_event SET details=$1 WHERE id=$2")
            .bind(details)
            .bind(first)
            .execute(admin)
            .await
            .unwrap();
        assert_eq!(result.rows_affected(), 1);
    };
    replace(&changed).await;
    run(op, "wrong-prefix").await;
    replace(original).await;
    assert_eq!(events().await, before);
    assert_eq!(ledger().await, prefix);
    fs::write("worker-guard", b"").unwrap();
    let lose = async |point: &str| {
        fs::write("fault", format!("Reopen-guard-{point}")).unwrap();
        run(op, point).await;
        assert_eq!(fs::read_to_string("commit-hit").unwrap(), point);
        fs::remove_file("commit-hit").unwrap();
        fs::remove_file("commit-drop").unwrap();
    };
    // One day was durable before this process. Drop the reply on
    // the next helper check after the remaining day has committed.
    lose("after-a").await;
    assert_eq!(days().await, 2);
    assert_eq!(checkpoints(admin).await, 1);
    let loaded = ledger().await;
    let partial = events().await;
    assert_eq!(partial.len(), before.len() + 1);
    assert!(before.iter().all(|row| partial.contains(row)));
    // No days remain. The next helper check guards the completion
    // row itself. Lose the first acknowledgement after its commit.
    lose("finish-a").await;
    fs::remove_file("worker-guard").unwrap();
    assert_eq!(checkpoints(admin).await, 2);
    let committed = events().await;
    assert_eq!(committed.len(), partial.len() + 1);
    assert!(partial.iter().all(|row| committed.contains(row)));
    fs::write("fault", "retry-load").unwrap();
    run(op, "loaded-retry").await;
    assert_eq!(events().await, committed);
    assert_eq!(ledger().await, loaded);
    assert_eq!(days().await, 2);
    assert!(!fs::exists("seal.json").unwrap());

    writeln!(
        std::io::stdout().lock(),
        "installed archive load retry passed"
    )
    .unwrap();
}

async fn check_before(
    admin: &PgPool,
    op: Uuid,
    day: chrono::NaiveDate,
    run: impl AsyncFn(Uuid, &str),
    events: impl AsyncFn() -> Vec<(Uuid, Value)>,
) {
    run(op, "valid").await;
    run(id(977), "wrong-operation").await;
    let path = original_node()
        .state_dir
        .join("first-cuts")
        .join(op.to_string())
        .join("body.ndjson");
    let offline = path.with_extension("offline");
    fs::rename(&path, &offline).unwrap();
    run(op, "missing-body").await;
    fs::rename(&offline, &path).unwrap();
    fs::rename("store-standby", "offline-preflight").unwrap();
    run(op, "offline").await;
    fs::rename("offline-preflight", "store-standby").unwrap();
    fs::write(
        "compare-target",
        metrilark_metering::archive::object_key(day),
    )
    .unwrap();
    // A fresh snapshot of the same ledger is fine. A different valid
    // certificate or frontier must invalidate the observation, even if
    // the replacement happens after the initial archive inspection.
    let original = fs::read("seal.json").unwrap();
    let mut seal: metrilark_metering::restore_capture::RecoverySeal =
        serde_json::from_slice(&original).unwrap();
    seal.snapshot_sha256 = [37; 32];
    fs::write("seal.json", serde_json::to_vec(&seal).unwrap()).unwrap();
    run(op, "valid").await;
    seal.certificate_id = id(979);
    fs::write("seal.json", serde_json::to_vec(&seal).unwrap()).unwrap();
    run(op, "certificate").await;
    fs::write("seal.json", &original).unwrap();
    seal = serde_json::from_slice(&original).unwrap();
    seal.sealed_until += chrono::Duration::hours(1);
    fs::write("new-seal.json", serde_json::to_vec(&seal).unwrap()).unwrap();
    fs::write("plan-interrupt", "new-seal").unwrap();
    run(op, "frontier-during-read").await;
    assert_eq!(fs::read("compare-hit").unwrap(), b"new-seal");
    fs::remove_file("compare-hit").unwrap();
    fs::write("seal.json", &original).unwrap();
    fs::write("plan-interrupt", "version").unwrap();
    run(op, "plan-version").await;
    assert_eq!(fs::read("compare-hit").unwrap(), b"version");
    fs::remove_file("compare-hit").unwrap();
    fs::write("compare-interrupt", "version").unwrap();
    run(op, "version").await;
    assert_eq!(fs::read("compare-hit").unwrap(), b"version");
    fs::remove_file("compare-hit").unwrap();
    fs::write("compare-interrupt", "disconnect").unwrap();
    run(op, "disconnect").await;
    assert_eq!(fs::read("compare-hit").unwrap(), b"disconnect");
    fs::rename("missing-standby", "store-standby").unwrap();
    fs::remove_file("compare-hit").unwrap();
    fs::remove_file("compare-target").unwrap();
    run(op, "valid").await;
    assert!(!fs::exists("calls").unwrap());
    run(id(977), "before-wrong-operation").await;
    // The audit alone cannot replace the persisted ancestry receipt.
    let original: Vec<u8> = sqlx::query_scalar(
        "SELECT receipt_sha256 FROM ledger_rebase_operation WHERE operation_id=$1",
    )
    .bind(op)
    .fetch_one(admin)
    .await
    .unwrap();
    let mut altered = original.clone();
    altered[0] ^= 1;
    let replace = async |value: &[u8]| {
        let changed = sqlx::query(
            "UPDATE ledger_rebase_operation SET receipt_sha256=$1 WHERE operation_id=$2",
        )
        .bind(value)
        .bind(op)
        .execute(admin)
        .await
        .unwrap();
        assert_eq!(changed.rows_affected(), 1);
    };
    replace(&altered).await;
    run(op, "before-ancestry").await;
    replace(&original).await;
    fs::rename(&path, &offline).unwrap();
    run(op, "before-missing-cut").await;
    fs::rename(&offline, &path).unwrap();
    assert!(!fs::exists("calls").unwrap());
    for (mode, case, point) in [
        ("Before-guard-before-b", "before-before-b", Some("before-b")),
        ("Before-exit", "before-exit", None),
        ("Before-guard-after-a", "before-after-a", Some("after-a")),
    ] {
        fs::write("fault", mode).unwrap();
        run(op, case).await;
        if let Some(point) = point {
            assert_eq!(fs::read_to_string("commit-hit").unwrap(), point);
            fs::remove_file("commit-hit").unwrap();
            fs::remove_file("commit-drop").unwrap();
        }
        no_corrections(admin).await;
    }
    let committed = events().await;
    fs::write("fault", "retry").unwrap();
    run(op, "already-started").await;
    run(op, "before-retry").await;
    assert_eq!(events().await, committed);
    assert_eq!(
        fs::read_to_string("calls").unwrap(),
        "Before\nBefore\nBefore\nReopen\n"
    );
    no_corrections(admin).await;
    writeln!(std::io::stdout().lock(), "installed before retry passed").unwrap();

    writeln!(
        std::io::stdout().lock(),
        "installed source preflight passed"
    )
    .unwrap();
}

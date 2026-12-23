//! Exercise the real operator, audit and helper with a fresh process for
//! each node call. Only this test's child sees the local SSH stand-in.
//! The stand-in has no PG credentials and cannot contact a remote node.
use super::*;
use crate::ArchiveLoader;
use metrilark_ingestion::budget_sampler::seed::sink_actor::gap::ReceiptRef;
use metrilark_ops::{
    fencing::node::{NodeTarget, NodeTargets, SshNodes},
    host::recovery::Endpoint,
    restore::{
        core::host_record::Slot,
        cp_restore::ledger::gap::{GapCorrection, GapError, GapSink},
    },
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    env,
    io::{Read, Write},
    net::Ipv4Addr,
    os::unix::fs::symlink,
    process::Command,
};

const TEST: &str = "held::remote::process::step_nine_across_process_exits";
const MODE: &str = "METRILARK_TEST_STEP9_PROCESS";

#[path = "process_hours.rs"]
mod hours;
#[path = "process_live.rs"]
mod live;
#[path = "process_origin.rs"]
mod origin;
#[path = "archive_reader.rs"]
mod reader;
#[path = "archive_restart.rs"]
mod restart;
#[path = "process_resume.rs"]
mod resume;
#[path = "process_retained.rs"]
mod retained;
#[path = "archive_transition.rs"]
mod transition;

fn has_selection() -> bool {
    crate::ledger_comparison::paired() || env::var(live::CASE).as_deref() == Ok("selected")
}

fn selected_day() -> chrono::NaiveDate {
    if env::var(live::CASE).as_deref() == Ok("selected") {
        crate::fixture_day().succ_opt().unwrap()
    } else {
        crate::fixture_day().pred_opt().unwrap()
    }
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn step_nine_across_process_exits() {
    match env::var(MODE).as_deref() {
        Ok("peer")
            if env::var("MOCK_COMMAND")
                .unwrap()
                .starts_with("recovery-choice ") =>
        {
            return on_heap(origin::choice_peer).await;
        }
        Ok("peer") => return peer(),
        Ok("prepare") => {
            assert_eq!(env::var(live::CASE).unwrap(), "selected");
            let root = env::current_dir().unwrap();
            return on_heap(|| run_fixture(&root)).await;
        }
        Ok("retained-owner") => return on_heap(retained::commit::owner).await,
        Ok("retained-commit") => return on_heap(retained::commit::child).await,
        Ok("retained-verify") => return on_heap(retained::attempt::child).await,
        Ok("retained-session") => return on_heap(retained::session::client).await,
        Ok("retained-read") => return on_heap(retained::reopen).await,
        Ok("operator") => return run_operator(),
        Ok("relay") => return reader::client(),
        Ok("recheck") => return on_heap(restart::recheck).await,
        Ok("retry-choice") => return on_heap(origin::retry).await,
        Ok("capture") => return on_heap(origin::capture_process).await,
        Ok("resume-hours") => return on_heap(resume::run).await,
        Err(env::VarError::NotPresent) => {}
        _ => panic!("invalid fixture role"),
    }
    let dir = env::temp_dir().join(format!("step9-{}", Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let tmp = Temp(dir.canonicalize().unwrap());
    let exe = env::current_exe().unwrap();
    symlink(&exe, tmp.0.join("peer")).unwrap();
    // The Rust test harness owns stdout. Give the fixture its own wire
    // through stderr and keep the harness text away from the protocol.
    let script = r#"#!/bin/sh
for last do :; done
case "$last" in
  "recovery-session --slot slot_a --operation "*)
    if test -f retained-capture.done || { test -f host-install.done && test -f selected-hours; }; then
        exec /usr/bin/env -i SSH_ORIGINAL_COMMAND="$last" /usr/local/bin/metrilark-host --ssh
    fi;;
esac
exec /usr/bin/env -i METRILARK_TEST_STEP9_PROCESS=peer MOCK_COMMAND="$last" ./peer --ignored --exact held::remote::process::step_nine_across_process_exits --nocapture 2>&1 >/dev/null
"#;
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o700)
        .open(tmp.0.join("ssh"))
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    if env::var(live::CASE).as_deref() == Ok("selected") {
        // No process-global environment mutation. The preparer owns both
        // ephemeral installations before the replacement operator starts.
        let mut prepare = Command::new(exe);
        prepare
            .current_dir(&tmp.0)
            .env_clear()
            .env("PATH", &tmp.0)
            .env(MODE, "prepare")
            .args(["--ignored", "--exact", TEST, "--nocapture"]);
        live::forward(&mut prepare);
        for key in ["HOST", "PORT", "DATABASE", "USER", "PASSWORD"] {
            let k = format!("METRILARK__CONTROL_DB__{key}");
            if let Some(value) = env::var_os(&k) {
                prepare.env(k, value);
            }
        }
        for key in [
            "METRILARK_TEST_RESTORE_PATH",
            "METRILARK_TEST_PITR_SOCKET",
            "METRILARK_TEST_ISOLATED_ARCHIVE",
            "METRILARK_TEST_ANALYTICS_PORT",
        ] {
            if let Some(value) = env::var_os(key) {
                prepare.env(key, value);
            }
        }
        assert!(prepare.status().unwrap().success());
        assert_eq!(fs::read(tmp.0.join("verified")).unwrap(), b"ok");
    } else {
        on_heap(|| run_fixture(&tmp.0)).await;
    }
}

// Only the installed actor holds this lock during the comparison. The
// registration nodes in the fixture use separate temporary directories.
fn comparison_active() -> bool {
    assert_eq!(
        env::var("METRILARK_TEST_ISOLATED_ARCHIVE").as_deref(),
        Ok("yes")
    );
    let file = fs::File::open("/srv/journal/slot_a/host.lock").unwrap();
    match file.try_lock() {
        Ok(()) => false,
        Err(fs::TryLockError::WouldBlock) => true,
        Err(error) => panic!("checking installed slot lock: {error:?}"),
    }
}

async fn run_fixture(root: &std::path::Path) {
    let mut operator = Command::new(env::current_exe().unwrap());
    operator
        .current_dir(root)
        .env_clear()
        .env("PATH", root)
        .env(MODE, "operator")
        .args(["--ignored", "--exact", TEST, "--nocapture"]);
    for key in ["HOST", "PORT", "DATABASE", "USER", "PASSWORD"] {
        let k = format!("METRILARK__CONTROL_DB__{key}");
        if let Some(v) = env::var_os(&k) {
            operator.env(k, v);
        }
    }
    live::forward(&mut operator);
    if env::var("PAIR_FIXTURE").as_deref() == Ok("linux-retained-v1") {
        assert!(rustix::process::geteuid().is_root());
        assert_eq!(env::var(live::CASE).as_deref(), Ok("retained"));
        operator.env(
            "PAIR_LEDGER_JOURNAL",
            env::var_os("PAIR_LEDGER_JOURNAL").unwrap(),
        );
        if retained::commit::installed() {
            operator.env("PAIR_INSTALLED", "yes");
            if env::var("PAIR_SSH").as_deref() == Ok("yes") {
                operator.env("PAIR_SSH", "yes");
            }
        }
        operator.env("PAIR_FIXTURE", "linux-retained-v1").env(
            "PAIR_WRITER_PASSWORD",
            env::var_os("PAIR_WRITER_PASSWORD").unwrap(),
        );
    }
    if env::var(live::CASE).as_deref() == Ok("retained") {
        for name in [retained::commit::AUDIT, retained::commit::OBSERVER] {
            operator.env(name, env::var_os(name).unwrap());
        }
    }
    if has_selection() && env::var("METRILARK_TEST_RESTORE_PATH").as_deref() == Ok("ordered") {
        operator.env("METRILARK_TEST_RESTORE_PATH", "ordered");
    }
    if let Ok(fault) = env::var("METRILARK_TEST_HOURS_FAULT") {
        operator.env("METRILARK_TEST_HOURS_FAULT", fault);
    }
    if env::var("METRILARK_TEST_HOURS_HOST").as_deref() == Ok("isolated-linux") {
        operator.env("METRILARK_TEST_HOURS_HOST", "isolated-linux");
        if env::var("METRILARK_TEST_LOST_RECEIPT").as_deref() == Ok("yes") {
            operator.env("METRILARK_TEST_LOST_RECEIPT", "yes");
            if env::var("METRILARK_TEST_CHANGED_ORG").as_deref() == Ok("yes") {
                operator.env("METRILARK_TEST_CHANGED_ORG", "yes");
            }
        }
        if let Some(port) = env::var_os("METRILARK_TEST_ANALYTICS_PORT") {
            operator.env("METRILARK_TEST_ANALYTICS_PORT", port).env(
                "METRILARK_TEST_ANALYTICS_KEY",
                env::var_os("METRILARK_TEST_ANALYTICS_KEY").unwrap(),
            );
        }
    }
    let bucket = if has_selection() {
        Box::pin(origin::before_replacement(root)).await
    } else {
        None
    };
    if let Some(bucket) = &bucket {
        operator.env(crate::archive_run::PORT, bucket.port.to_string());
        if env::var("METRILARK_TEST_ISOLATED_ARCHIVE").as_deref() == Ok("yes") {
            operator.env("METRILARK_TEST_ISOLATED_SELECTION", "yes");
            let port = env::var("METRILARK_TEST_ANALYTICS_PORT").unwrap();
            operator.env("METRILARK_TEST_ANALYTICS_PORT", port);
            let dir = root.to_path_buf();
            bucket.on_pinned_read(move |key| {
                let trigger = dir.join("compare-interrupt");
                if !trigger.exists() {
                    return None;
                }
                if fs::read_to_string(dir.join("compare-target")).unwrap() != key {
                    return None;
                }
                let fault = fs::read_to_string(&trigger).unwrap();
                // The operator reads versions before the actor starts.
                // Arm this barrier only for the verifier inside the slot.
                if fault == "during-compare" && !comparison_active() {
                    return None;
                }
                fs::rename(trigger, dir.join("compare-hit")).unwrap();
                match fault.as_str() {
                    "rebind" | "during-compare" => {
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(10);
                        while !dir.join("rebind-done").exists() {
                            assert!(std::time::Instant::now() < deadline);
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                        None
                    }
                    "disconnect" => {
                        fs::rename(dir.join("store-standby"), dir.join("missing-standby")).unwrap();
                        None
                    }
                    "new-seal" => {
                        fs::rename(dir.join("new-seal.json"), dir.join("seal.json")).unwrap();
                        None
                    }
                    "version" => Some(crate::archive_bucket::Fault::WrongVersion),
                    "before-a" | "after-b" => {
                        fs::write(dir.join("commit-drop"), fault).unwrap();
                        None
                    }
                    _ => panic!("unexpected fault"),
                }
            });
        }
    }
    if bucket.is_some() {
        crate::archive_pitr::recover(&mut operator);
    }
    // The test supervisor owns the replacement database across process exits.
    if env::var("METRILARK_TEST_ISOLATED_ARCHIVE").as_deref() == Ok("yes") {
        let bucket = bucket.as_ref().unwrap();
        Box::pin(restart::supervise(root, operator, bucket.port)).await;
    } else {
        assert!(operator.status().unwrap().success());
    }
    assert_eq!(fs::read(root.join("verified")).unwrap(), b"ok");
}

fn frame(bytes: &mut Vec<u8>, value: &impl Serialize) {
    let encoded = serde_json::to_vec(value).unwrap();
    assert!(encoded.len() <= 48 * 1024);
    bytes.extend_from_slice(&(encoded.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&encoded);
}

// Independent wire fixture. A valid response can still be followed by
// a failing child exit, and a disconnected peer can return only a prefix.
fn peer() {
    assert!(env::var_os("METRILARK__CONTROL_DB__PASSWORD").is_none());
    assert!(env::var_os(live::PASSWORD).is_none());
    let mut input = std::io::stdin().lock();
    let mut len = [0u8; 4];
    input.read_exact(&mut len).unwrap();
    let n = u32::from_be_bytes(len) as usize;
    assert!((1..=48 * 1024).contains(&n));
    let mut bytes = vec![0; n];
    input.read_exact(&mut bytes).unwrap();
    assert_eq!(input.read(&mut len).unwrap(), 0);
    let call: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(call["environment"], "test");
    if call.get("candidate").is_some() {
        return live::quiet(&call, &bytes);
    }
    assert_eq!(call["slot"], "slot_a");
    if call.get("step").is_none() {
        return live::probe(&call, &bytes);
    }
    if call["op"]["target"]["epoch"] == 1 {
        assert_eq!(call["volume"], id(77).to_string());
    } else {
        assert!(call.get("volume").is_none());
    }
    let step = &call["step"];
    let name = step["step"].as_str().unwrap();
    let id = call["op"]["operation_id"].as_str().unwrap();
    assert_eq!(
        env::var("MOCK_COMMAND").unwrap(),
        format!("recovery-session --slot slot_a --operation {id}")
    );
    let file = match name {
        "Before" | "Reopen" => "before.frame",
        "Gap" => "gap.frame",
        "Prepare" => "prepare.frame",
        "Hours" => "hours.frame",
        _ => panic!("unknown phase"),
    };
    let mode = fs::read_to_string("fault").unwrap();
    let tag = if name == "Gap" && !step["expected"].is_null() {
        "Replay"
    } else if name == "Hours" && !step["job"]["prior"].is_null() {
        let stored = &step["job"]["inventory"];
        assert_eq!(stored["kind"], "Stored");
        assert_eq!(stored.as_object().unwrap().len(), 3);
        assert!(stored.get("manifest").is_none());
        "ReadHours"
    } else {
        name
    };
    if mode == format!("{tag}-writer") {
        fs::write("writer-returned", tag).unwrap();
    }
    writeln!(
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("calls")
            .unwrap(),
        "{tag}"
    )
    .unwrap();
    // Only arm a loss after the requested actor has finished its work.
    // The following two choice channels are separate child processes.
    if let Some(point) = mode.strip_prefix(&format!("{tag}-guard-")) {
        assert!(matches!(
            point,
            "before-a"
                | "before-b"
                | "after-a"
                | "after-b"
                | "finish-a"
                | "apply-before-b"
                | "apply-after-a"
        ));
        fs::write("commit-drop", point).unwrap();
    }
    if mode == format!("{tag}-close") {
        return;
    }
    if mode == format!("{tag}-lost") {
        fs::write("delayed", tag).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(650));
    }
    if matches!(tag, "Prepare" | "Hours") && mode == format!("{tag}-drift") {
        fs::write("preparing", b"").unwrap();
        let start = std::time::Instant::now();
        while fs::exists("preparing").unwrap() {
            assert!(start.elapsed() < std::time::Duration::from_secs(8));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    let echo: [u8; 32] = Sha256::new()
        .chain_update(b"metrilark-recovery-session-v1\0")
        .chain_update(&bytes)
        .finalize()
        .into();
    let mut out = Vec::new();
    frame(&mut out, &echo);
    out.extend(fs::read(file).unwrap());
    let end = json!({"step":"recovery-session","slot":"slot_a","operation":id,"done":true});
    writeln!(out, "{end}").unwrap();
    if mode == format!("{tag}-cut") {
        out.truncate(out.len() / 2);
    }
    if mode == format!("{tag}-extra") {
        out.push(0);
    }
    let mut stdout = std::io::stderr().lock();
    stdout.write_all(&out).unwrap();
    stdout.flush().unwrap();
    if mode == format!("{tag}-exit") {
        std::process::exit(75);
    }
}

fn existing_nodes() -> SshNodes {
    let root = env::current_dir().unwrap();
    assert_eq!(env::var_os("PATH").unwrap(), root.as_os_str());
    assert!(root.join("ssh").is_file());
    let target = |n| NodeTarget {
        address: Ipv4Addr::LOCALHOST,
        incarnation: id(n),
    };
    SshNodes::new(
        Some("test"),
        NodeTargets {
            environment: "test".into(),
            slot_a: target(1),
            slot_b: target(2),
            state_dir: root,
        },
    )
    .unwrap()
}

fn nodes() -> SshNodes {
    let nodes = existing_nodes();
    if matches!(
        env::var(MODE).as_deref(),
        Ok("capture" | "retry-choice" | "recheck")
    ) || (env::var(MODE).as_deref() == Ok("operator")
        && env::var(live::CASE).as_deref() == Ok("selected"))
    {
        return nodes;
    }
    fs::create_dir("known_hosts").unwrap();
    fs::write(nodes.known_hosts(Slot::A), b"fixture").unwrap();
    fs::write(nodes.known_hosts(Slot::B), b"fixture").unwrap();
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open("operator-node-key")
        .unwrap();
    nodes
}

struct Collect(Vec<GapCorrection>);
impl GapSink for Collect {
    async fn restore_gap(&mut self, row: &GapCorrection, _: &Value) -> Result<Uuid, GapError> {
        self.0.push(row.clone());
        Ok(Uuid::new_v4())
    }
}

#[derive(Serialize)]
struct HeldWindow {
    cursor: seed::Cursor,
    status: Option<Uuid>,
}

#[derive(Serialize)]
struct Before {
    step: &'static str,
    source: ReceiptRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    window: Option<HeldWindow>,
    sealed_until: chrono::DateTime<chrono::Utc>,
}
#[derive(Serialize)]
struct Captured {
    step: &'static str,
    receipt: seed::Receipt,
    corrections: Value,
}
#[derive(Serialize)]
struct Prepared {
    step: &'static str,
    original: seed::sink_actor::gap::Prearchive,
}

/// The operator child's stack, stated here rather than inherited from
/// libtest or `RUST_MIN_STACK`. It equals the libtest default. A debug
/// build's worst static path below `operator` measured about 1.13 MB;
/// measure again before raising this instead of shrinking the frames.
const OPERATOR_STACK: usize = 2 * 1024 * 1024;

fn run_operator() {
    std::thread::Builder::new()
        .name("step9-operator".into())
        .stack_size(OPERATOR_STACK)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(on_heap(operator));
        })
        .unwrap()
        .join()
        .unwrap();
}

type Recovered = Result<Vec<Uuid>, metrilark_ops::restore::cp_failover::FailoverError>;

/// `Box::pin(f(..))` still builds `f(..)` in the caller's frame first.
/// Calling `make` here keeps that temporary in this short-lived frame.
fn on_heap<F: Future>(make: impl FnOnce() -> F) -> std::pin::Pin<Box<F>> {
    Box::pin(make())
}

// `operator` runs on the `step9-operator` thread with its declared
// `OPERATOR_STACK` of 2 MiB (`run_operator`). In a debug build every
// future written inline there keeps its own stack slot in that one frame,
// so the step 9 futures it repeats grew the frame past 1 MiB and the
// selected-copy path overflowed. Build each one here and hand back a box.
fn live_attempt<'a>(
    cp: &'a Failover,
    source: metrilark_ops::restore::cp_failover::ledger_gap::LiveRecovery<'a>,
    journal: &'a PgPool,
    endpoint: Endpoint<'a>,
    plan: Option<&'a ArchivePlan>,
    loader: &'a mut CpArchiveLoader,
    writer: &'a mut CpGapWriter,
) -> std::pin::Pin<Box<impl Future<Output = Recovered> + 'a>> {
    Box::pin(cp.recover_live_gap_on(source, journal, endpoint, plan, loader, writer))
}

#[allow(clippy::too_many_arguments)]
fn timed_attempt<'a>(
    cp: &'a Failover,
    live: Option<&'a live::Fixture>,
    endpoint: Endpoint<'a>,
    op: &'a seed::Operation,
    journal: Option<&'a metrilark_ops::restore::journal::exposure::ExposureSnapshot>,
    plan: Option<&'a ArchivePlan>,
    loader: &'a mut CpArchiveLoader,
    writer: &'a mut CpGapWriter,
) -> std::pin::Pin<Box<impl Future<Output = Recovered> + 'a>> {
    Box::pin(async move {
        let run = async move {
            if let Some(f) = live {
                let source = f.operation(op.operation_id);
                live_attempt(cp, source, &f.pool, endpoint, plan, loader, writer).await
            } else {
                Box::pin(cp.recover_gap_on(endpoint, op, journal, None, loader, writer)).await
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), run)
            .await
            .unwrap()
    })
}

async fn operator() {
    let nodes = nodes();
    let endpoint = Endpoint::Remote(&nodes, Slot::A);
    let (db, req) = on_heap(crate::archive_pitr::open).await;
    if has_selection() && env::var("METRILARK_TEST_RESTORE_PATH").as_deref() == Ok("ordered") {
        // This organization has no projects or events, but belongs to
        // the inventory the worker must still recognize after replay.
        crate::ledger_comparison::empty_organization(&db.admin).await;
        // The deletion fence predates the original hourly observation.
        // Introducing it at step 15 would change the exclusion set.
        sqlx::query("INSERT INTO deletion_registry(registry_seq,id,kind,organization_id,project_id,up_to_generation,fenced_at)
            VALUES(1,$1,'project',$2,$3,1,$4)")
            .bind(id(96)).bind(id(97)).bind(id(98))
            .bind(crate::fixture_hour(0)).execute(&db.admin).await.unwrap();
    }
    if has_selection() && !crate::archive_pitr::recovered() {
        let name = fs::read_to_string("original-database").unwrap();
        let cleared:bool=sqlx::query_scalar("SELECT current_database()::text<>$1 AND NOT EXISTS (SELECT FROM pg_database WHERE datname::text=$1)").bind(name).fetch_one(&db.admin).await.unwrap();
        assert!(cleared);
    }
    let live = on_heap(|| live::Fixture::connect(&db.admin)).await;
    let plan = live.as_ref().and_then(|f| f.plan.as_ref());
    let worker_pool = if env::var("PAIR_FIXTURE").as_deref() == Ok("linux-retained-v1") {
        crate::login_with(
            &db.admin,
            "ledger_writer",
            &env::var("PAIR_WRITER_PASSWORD").unwrap(),
        )
        .await
    } else {
        login(&db.admin, "ledger_writer").await
    };
    let audit = if env::var(live::CASE).as_deref() == Ok("retained") {
        crate::login_with(
            &db.admin,
            "cp_failover",
            &env::var(retained::commit::AUDIT).unwrap(),
        )
        .await
    } else {
        login(&db.admin, "cp_failover").await
    };
    let restore = login(&db.admin, "cp_restore").await;
    let cp = Failover::new(audit.clone());
    ordinary_seal(&worker_pool, req.from_hour + Duration::hours(1)).await;
    let seal = recovery_seal(&worker_pool).await.unwrap();
    let (mut op, journal) = operation(&seal);
    let exposure = if let Some(f) = &live {
        op.target = op.source.cp_cursor.origin;
        op.scope.organization = seed::OrganizationScope::All;
        if on_heap(|| f.check_only(&cp, endpoint, &op, &seal, &db.admin)).await {
            if f.needs_confirmation() {
                on_heap(|| origin::confirm(f, &cp, endpoint, &op, &db.admin, &restore)).await;
                on_heap(|| origin::confirm_replay(f, &cp, endpoint, &op, &db.admin)).await;
                on_heap(|| f.check_replay(&cp, endpoint, &op, &restore)).await;
            }
            assert_eq!(checkpoints(&db.admin).await, i64::from(f.expects_replay()));
            no_corrections(&db.admin).await;
            // A fresh RR transaction has its own snapshot identity.
            let after = recovery_seal(&worker_pool).await.unwrap();
            assert_ne!(after.snapshot_sha256, [0; 32]);
            assert_eq!(
                after,
                RecoverySeal {
                    snapshot_sha256: after.snapshot_sha256,
                    ..seal
                }
            );
            if f.expects_replay() {
                on_heap(|| retained::exercise(&db.admin, &cp, &worker_pool, &f.pool, &op)).await;
            }
            fs::write("verified", "ok").unwrap();
            return;
        }
        let exposure = on_heap(|| f.inspect(&cp, endpoint, &op, &journal, &seal)).await;
        on_heap(|| origin::confirm(f, &cp, endpoint, &op, &db.admin, &restore)).await;
        exposure
    } else {
        cp.pause_for_restore("restore_test").await.unwrap();
        cp.begin_gap(&op, &journal, None)
            .await
            .unwrap()
            .exposure_id()
    };
    let files = Files::new(&op);
    let store = files.store();
    store.pin_source_intent(&op, exposure).unwrap();
    let held = inputs(&files, &op, &seal);
    let pre = BeforeArchive::check(&op, &seal, &journal, &[], &held, exposure).unwrap();
    if let Some(fixture) = &live {
        assert!(matches!(pre.freeze(&store), Err(seed::Closed::Partial)));
        let options = (*fixture.pool.connect_options())
            .clone()
            .username("budget_sampler");
        let status = seed::LiveBaseline::capture(&options, op.operation_id, op.target)
            .await
            .unwrap();
        let pin = store.pin_live(op.operation_id, op.target, &status).unwrap();
        assert_eq!(
            Some(pin),
            op.live_window_reference(held.source.envelope.cursor)
                .unwrap()
        );
    }
    let source = pre.freeze(&store).unwrap();
    let mut before = Vec::new();
    frame(
        &mut before,
        &Before {
            step: "Before",
            source,
            window: live.as_ref().map(|_| HeldWindow {
                cursor: held.source.envelope.cursor,
                status: store
                    .read_prearchive(op.operation_id, op.target, source)
                    .unwrap()
                    .live_window,
            }),
            sealed_until: seal.sealed_until,
        },
    );
    fs::write("before.frame", before).unwrap();

    let mut loader = CpArchiveLoader::new(restore.clone());
    let mut writer = CpGapWriter::new(restore.clone());
    macro_rules! lost_guard {
        ($phase:literal, $stage:literal) => {
            if let Some(f) = &live
                && plan.is_none()
            {
                for leader in [false, true] {
                    let short = live::Fixture::expiring(&f.pool, leader).await;
                    fs::write("fault", concat!($phase, "-lost")).unwrap();
                    let result = live_attempt(
                        &cp,
                        f.operation(op.operation_id),
                        &short,
                        endpoint,
                        plan,
                        &mut loader,
                        &mut writer,
                    )
                    .await;
                    short.close().await;
                    assert_eq!(fs::read_to_string("delayed").unwrap(), $phase);
                    fs::remove_file("delayed").unwrap();
                    assert!(result.is_err(), "{} leader={leader}", $phase);
                    assert_eq!(checkpoints(&db.admin).await, $stage, "{}", $phase);
                    no_corrections(&db.admin).await;
                }
            }
        };
    }
    lost_guard!("Before", 0);
    macro_rules! attempt {
        ($fault:expr,$journal:expr) => {{
            fs::write("fault", $fault).unwrap();
            timed_attempt(
                &cp,
                live.as_ref(),
                endpoint,
                &op,
                $journal,
                plan,
                &mut loader,
                &mut writer,
            )
            .await
        }};
    }
    let selected = env::var(live::CASE).as_deref() == Ok("selected");
    macro_rules! lose_guard {
        ($name:literal,$point:literal,$stage:literal) => {
            if selected {
                let mode = concat!($name, "-guard-", $point);
                assert!(attempt!(mode, None).is_err(), "{mode}");
                fs::remove_file("commit-drop").unwrap();
                assert_eq!(fs::read_to_string("commit-hit").unwrap(), $point, "{mode}");
                fs::remove_file("commit-hit").unwrap();
                assert_eq!(checkpoints(&db.admin).await, $stage, "{mode}");
                no_corrections(&db.admin).await;
            }
        };
    }
    macro_rules! writer_returned {
        ($phase:literal, $stage:literal) => {
            if live.is_some() && plan.is_none() {
                assert!(attempt!(concat!($phase, "-writer"), None).is_err());
                assert_eq!(fs::read_to_string("writer-observed").unwrap(), $phase);
                fs::remove_file("writer-returned").unwrap();
                fs::remove_file("writer-observed").unwrap();
                assert_eq!(checkpoints(&db.admin).await, $stage, "{}", $phase);
                no_corrections(&db.admin).await;
            }
        };
    }
    writer_returned!("Before", 0);
    let separate = env::var("METRILARK_TEST_ISOLATED_SELECTION").as_deref() == Ok("yes");
    if separate {
        let day = plan.unwrap().days.last().unwrap().day;
        on_heap(|| origin::preflight::exercise(&db.admin, op.operation_id, day)).await;
    } else {
        lose_guard!("Before", "before-b", 0);
    }
    for (fault, j, expected) in [
        ("Before-exit", Some(&journal), 0),
        ("Reopen-cut", Some(&journal), 1),
        ("Gap-close", None, 2),
    ] {
        if separate && fault == "Before-exit" {
            continue;
        }
        if !separate && fault == "Reopen-cut" {
            // The first audit row committed, but its final reply was lost.
            lose_guard!("Before", "after-a", 1);
        }
        if fault == "Gap-close" {
            lose_guard!("Reopen", "before-a", 1);
            if selected {
                // A restart after a durable first checkpoint is not a
                // continuation of the standby observed during step 7.
                let calls = fs::read("calls").unwrap();
                fs::write("quiet-fault", "restart-b").unwrap();
                fs::write("quiet-audit", b"").unwrap();
                assert!(attempt!("standby-changed", None).is_err());
                assert_eq!(
                    fs::read_to_string("quiet-audit").unwrap(),
                    "slot_b\nslot_a\n"
                );
                fs::remove_file("quiet-audit").unwrap();
                fs::remove_file("quiet-fault").unwrap();
                assert_eq!(fs::read("calls").unwrap(), calls);
                assert_eq!(checkpoints(&db.admin).await, 1);
                assert_eq!(count(&db.admin,"SELECT count(*) FROM operator_event WHERE details->>'helper'='ledger_archive_load'").await,0);
            }
            if live.is_some() {
                // Every retry must use the audit. No second seal is available.
                fs::remove_file("seal.json").unwrap();
            }
            if let Some(list) = plan {
                let day = loader.load(&list.days[0]).await.unwrap();
                let inserted = if env::var(live::CASE).as_deref() == Ok("selected") {
                    assert_eq!(list.days[0].day, crate::fixture_day());
                    assert_eq!(list.days[0].usage[0]["units"], 12);
                    // The initial database and the replacement both contain this sealed hour.
                    i64::from(crate::ledger_comparison::paired())
                } else {
                    i64::from(list.totals.contains_key(&id(7)))
                };
                let rows = if selected && crate::ledger_comparison::paired() {
                    2
                } else {
                    1
                };
                assert_eq!((day.inserted, day.skipped), (inserted, rows - inserted));
                assert_eq!(checkpoints(&db.admin).await, 1);
                let f = live.as_ref().unwrap();
                assert!(
                    live_attempt(
                        &cp,
                        f.operation(op.operation_id),
                        &f.pool,
                        endpoint,
                        None,
                        &mut loader,
                        &mut writer
                    )
                    .await
                    .is_err()
                );
            }
        }
        if separate && fault == "Gap-close" {
            let day = plan.unwrap().days.last().unwrap().day;
            on_heap(|| origin::preflight::load(&db.admin, op.operation_id, day)).await;
        }
        assert!(attempt!(fault, j).is_err());
        assert_eq!(checkpoints(&db.admin).await, expected, "{fault}");
        no_corrections(&db.admin).await;
        if fault == "Reopen-cut" {
            lost_guard!("Reopen", 1);
            writer_returned!("Reopen", 1);
        }
    }
    if let Some(f) = &live {
        on_heap(|| f.refuse_drift(&db.admin, &cp, endpoint, &op, &restore)).await;
    } else {
        assert!(matches!(
            cp.select_gap(&op, None, None).await,
            Ok(GapStart::Resume(_))
        ));
    }
    assert_eq!(checkpoints(&db.admin).await, 2);
    no_corrections(&db.admin).await;
    let archive = live::archive_pin(&db.admin, plan).await;
    if live.is_some() && plan.is_none() {
        on_heap(|| origin::refuse_changed_audit(&db.admin, &cp, op.operation_id)).await;
    }
    let pass = pre.after_archive(&store, source, archive).unwrap();
    let bytes = on_heap(|| worker(&worker_pool, &pass, &seal, true)).await;
    worker_pool.close().await;
    let receipt = files.save(
        &op,
        ArtifactKind::SeedGapActuals,
        op.source.cp_cursor,
        &bytes,
    );
    let mut collector = Collect(Vec::new());
    pass.apply(&store, &receipt, &mut collector).await.unwrap();
    let rows = collector.0;
    assert_eq!(rows.len(), 2);
    let original = pass.worker_request().original;
    let mut digest = Sha256::new().chain_update(b"metrilark-gap-corrections-v1\0");
    serde_json::to_writer(
        &mut digest,
        &(
            &op,
            source,
            archive,
            &receipt,
            original.decision,
            rows.len(),
            &rows,
        ),
    )
    .unwrap();
    let sha256: [u8; 32] = digest.finalize().into();
    let mut captured = Vec::new();
    frame(
        &mut captured,
        &Captured {
            step: "Gap",
            receipt,
            corrections: json!({"count":rows.len(),"sha256":sha256}),
        },
    );
    fs::write("gap.frame", captured).unwrap();
    lost_guard!("Gap", 2);
    if separate {
        let day = plan.unwrap().days.last().unwrap().day;
        on_heap(|| origin::preflight::capture(&db.admin, op.operation_id, day)).await;
    } else {
        lose_guard!("Gap", "before-b", 2);
    }
    writer_returned!("Gap", 2);
    let mut prepared = Vec::new();
    frame(
        &mut prepared,
        &Prepared {
            step: "Prepared",
            original,
        },
    );
    frame(&mut prepared, &rows);
    fs::write("prepare.frame", prepared).unwrap();
    for (fault, expected) in [
        ("Gap-exit", 2),
        ("Prepare-cut", 3),
        ("Replay-exit", 3),
        ("Prepare-extra", 3),
        ("Prepare-exit", 3),
    ] {
        if separate && fault == "Gap-exit" {
            continue;
        }
        assert!(attempt!(fault, None).is_err());
        assert_eq!(checkpoints(&db.admin).await, expected, "{fault}");
        no_corrections(&db.admin).await;
    }
    lost_guard!("Prepare", 3);
    lose_guard!("Prepare", "before-a", 3);
    writer_returned!("Prepare", 3);
    if let Some(f) = &live
        && plan.is_none()
    {
        // The journal is still locked, but the control-plane pause
        // transaction can independently expire while waiting on the node.
        let short = live::Fixture::short_lived(&audit).await;
        fs::write("fault", "Prepare-lost").unwrap();
        let short_cp = Failover::new(short.clone());
        let result = live_attempt(
            &short_cp,
            f.operation(op.operation_id),
            &f.pool,
            endpoint,
            plan,
            &mut loader,
            &mut writer,
        )
        .await;
        short.close().await;
        assert_eq!(fs::read_to_string("delayed").unwrap(), "Prepare");
        fs::remove_file("delayed").unwrap();
        assert!(result.is_err());
        assert_eq!(checkpoints(&db.admin).await, 3);
        no_corrections(&db.admin).await;
    }
    let first = if let Some(f) = &live {
        on_heap(|| f.drift_while_preparing(&db.admin, &cp, endpoint, op.operation_id, &restore))
            .await;
        Some(
            on_heap(|| f.partial_batch(&db.admin, &audit, &restore, endpoint, op.operation_id))
                .await,
        )
    } else {
        None
    };
    if separate {
        let day = plan.unwrap().days.last().unwrap().day;
        on_heap(|| origin::preflight::apply(&db.admin, op.operation_id, day)).await;
    }
    let ids = attempt!("none", None).unwrap();
    if separate {
        let applied: Vec<Uuid> = sqlx::query_scalar(
            "SELECT adjustment_id FROM ledger_restore_gap_operation ORDER BY adjustment_id",
        )
        .fetch_all(&db.admin)
        .await
        .unwrap();
        let mut expected = ids.clone();
        expected.sort_unstable();
        assert_eq!(applied, expected);
    }
    assert_eq!(ids.len(), 2);
    if let Some(first) = first {
        assert_eq!(ids[0], first);
    }
    assert!(attempt!("Prepare-close", None).is_err());
    assert_eq!(attempt!("none", None).unwrap(), ids);
    assert_eq!(checkpoints(&db.admin).await, 4);
    assert_eq!(live::archive_pin(&db.admin, plan).await, archive);
    assert_eq!(
        count(
            &db.admin,
            "SELECT count(*) FROM ledger_restore_gap_operation"
        )
        .await,
        2
    );
    if env::var(live::CASE).as_deref() == Ok("selected") {
        let units:Vec<i64>=sqlx::query_scalar("SELECT units FROM usage_ledger WHERE organization_id=$1 AND environment_id=$2 AND hour_utc=$3")
        .bind(id(7)).bind(id(9)).bind(selected_day().and_hms_opt(23,0,0).unwrap().and_utc()).fetch_all(&db.admin).await.unwrap();
        assert_eq!(units, [5]);
        let loaded:Vec<(i64,i64)>=sqlx::query_as("SELECT (details->>'inserted')::bigint,(details->>'skipped')::bigint FROM operator_event WHERE details->>'helper'='ledger_archive_load' ORDER BY id").fetch_all(&db.admin).await.unwrap();
        assert_eq!(
            loaded,
            [(i64::from(crate::ledger_comparison::paired()), 1), (1, 0)]
        );
    }
    let calls = fs::read_to_string("calls").unwrap();
    // One interrupted exchange each for the snapshot, worker key and
    // reappearing writer. Each must reach the node exactly once.
    let extra = 3 * usize::from(live.is_some() && plan.is_none());
    // The lost post-commit reply replaces the normal successful Before.
    // A restart reads the existing audit row without freezing it again.
    assert_eq!(
        calls.lines().filter(|s| *s == "Before").count(),
        2 + extra + usize::from(selected)
    );
    assert_eq!(
        calls.lines().filter(|s| *s == "Gap").count(),
        3 + extra + usize::from(selected)
    );
    assert!(calls.ends_with("Reopen\nReplay\nPrepare\n"));
    if let Some(f) = &live {
        on_heap(|| hours::reopen(&db.admin, f, &files, &op, source, endpoint)).await;
    }
    restore.close().await;
    audit.close().await;
    fs::write("verified", "ok").unwrap();
}

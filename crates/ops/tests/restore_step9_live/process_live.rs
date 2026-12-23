//! Optional second cluster supplied only by scripts/dev/restore_step9_live.py.
//! The node fixture receives no database connections or passwords.
use super::*;
use crate::{PgConnectOptions, PgPoolOptions, execute};
use metrilark_ops::restore::journal::{
    exposure,
    rollback::{CursorLead, RollbackError},
};

pub(super) const CASE: &str = "METRILARK_TEST_STEP9_CASE";
const PORT: &str = "METRILARK_TEST_STEP9_PORT";
const DATABASE: &str = "METRILARK_TEST_STEP9_DATABASE";
pub(super) const PASSWORD: &str = "METRILARK_TEST_STEP9_PASSWORD";
const OBSERVE: &str = "METRILARK_TEST_STEP9_OBSERVER";
const RESUME: &str = "METRILARK_TEST_STEP9_RESUME";

pub(super) fn forward(child: &mut Command) {
    if env::var_os(CASE).is_some() {
        if let Some(day) = env::var_os("METRILARK_TEST_STEP9_DAY") {
            child.env("METRILARK_TEST_STEP9_DAY", day);
        }
        for key in [CASE, PORT, DATABASE, PASSWORD] {
            child.env(key, env::var_os(key).unwrap());
        }
        if env::var(CASE).as_deref() == Ok("physical") {
            for key in [OBSERVE, RESUME] {
                child.env(key, env::var_os(key).unwrap());
            }
        }
    }
}

fn local_request(path: &std::path::Path, command: u8) -> Vec<u8> {
    let mut socket = std::os::unix::net::UnixStream::connect(path).unwrap();
    socket
        .set_read_timeout(Some(std::time::Duration::from_secs(20)))
        .unwrap();
    socket.write_all(&[command]).unwrap();
    let mut bytes = Vec::new();
    socket.take(4097).read_to_end(&mut bytes).unwrap();
    assert!((1..=4096).contains(&bytes.len()));
    bytes
}

pub(super) fn resume_replica() {
    let path = PathBuf::from(env::var_os(RESUME).unwrap());
    assert_eq!(local_request(&path, b'R'), b"ok");
}

pub(super) fn quiet(call: &Value, bytes: &[u8]) {
    use metrilark_ingestion::journal_guard::RecoveryObservation;
    let op = call["operation"].as_str().unwrap();
    let slot = call["slot"].as_str().unwrap();
    let nonce = call["nonce"].as_str().unwrap();
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(Uuid::parse_str(nonce).unwrap().to_string())
        .unwrap();
    assert!(matches!(slot, "slot_a" | "slot_b"));
    assert_eq!(
        env::var("MOCK_COMMAND").unwrap(),
        format!("recovery-quiet --slot {slot} --operation {op}")
    );
    let mode = fs::read_to_string("quiet-fault").unwrap_or_default();
    if fs::exists("quiet-audit").unwrap() {
        // A quiet probe would fail on a real node if either guarded
        // session had not released the store yet.
        assert!(origin::original_node().store().lock().is_ok());
        assert!(origin::original_standby().store().lock().is_ok());
        assert!(call["boundary"][0].as_u64().unwrap() > 0);
        let mut trace = fs::OpenOptions::new()
            .append(true)
            .open("quiet-audit")
            .unwrap();
        writeln!(trace, "{slot}").unwrap();
    }
    let mut standby = slot == "slot_b";
    let mut writers = 0;
    let mut request = String::from_utf8(bytes.to_vec()).unwrap();
    if standby {
        match mode.as_str() {
            "unreachable" => std::process::exit(255),
            "primary" => standby = false,
            "assignment" => {
                request = request.replace(
                    call["candidate"][1].as_str().unwrap(),
                    &Uuid::new_v4().to_string(),
                )
            }
            "nonce" => request = request.replace(nonce, &Uuid::new_v4().to_string()),
            "operation" => request = request.replace(op, &Uuid::new_v4().to_string()),
            "pause" => {
                request =
                    request.replace(call["pause"].as_str().unwrap(), &Uuid::new_v4().to_string())
            }
            "writer" => writers = 1,
            "invalid" => writers = -1,
            _ => {}
        }
    } else if let Ok(tag) = fs::read_to_string("writer-returned") {
        fs::write("writer-observed", tag).unwrap();
        writers = 1;
    }
    assert_eq!(call["version"], 4);
    let boundary = call["boundary"][0].as_u64();
    let mut durable = boundary.unwrap_or(4096);
    let mut pin = if standby { 19u8 } else { 21 };
    if let Some(lsn) = boundary {
        let fault = fs::read_to_string("cut-fault").unwrap_or_default();
        if !fault.is_empty() {
            fs::write(format!("seen-{slot}"), lsn.to_string()).unwrap();
        }
        match (slot, fault.as_str()) {
            ("slot_b", "behind") | ("slot_a", "not-flushed") => durable = lsn - 1,
            ("slot_b", "replaced-b") | ("slot_a", "replaced-a") => pin += 1,
            ("slot_b", "lost-after-publish") => std::process::exit(75),
            _ => {}
        }
    }
    let registration = serde_json::to_string(&[pin; 32]).unwrap();
    let actual: RecoveryObservation = if fs::exists("observer").unwrap() {
        assert!(env::var_os(RESUME).is_none());
        let bytes = local_request(
            std::path::Path::new("observer"),
            if standby { b'B' } else { b'A' },
        );
        let observed: RecoveryObservation = serde_json::from_slice(&bytes).unwrap();
        if let Some(lsn) = boundary {
            let tag = if observed.durable < lsn {
                "behind"
            } else {
                "ready"
            };
            fs::write(format!("{tag}-{slot}"), lsn.to_string()).unwrap();
        }
        observed
    } else {
        let mut sample = call["primary"].clone();
        sample["standby"] = json!(standby);
        sample["writers"] = json!(writers);
        sample["durable"] = json!(durable);
        serde_json::from_value(sample).unwrap()
    };
    let mut actual = actual;
    if matches!(
        (slot, mode.as_str()),
        ("slot_a", "restart-a") | ("slot_b", "restart-b")
    ) {
        actual.started += chrono::Duration::seconds(1);
    }
    let actual = serde_json::to_string(&actual).unwrap();
    let body =
        format!(r#"{{"request":{request},"actual":{actual},"registration":{registration}}}"#);
    let mut out = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
    out.extend(body.as_bytes());
    let end = json!({"step":"recovery-quiet","slot":slot,"operation":op,"done":true});
    writeln!(out, "{end}").unwrap();
    if mode == "extra" {
        out.push(0);
    }
    std::io::stderr().write_all(&out).unwrap();
    if mode == "exit" {
        std::process::exit(75);
    }
}

pub(super) fn observed_fault(header: &Header, fault: &str) {
    assert_eq!(fs::read_to_string("cut-fault").unwrap(), fault);
    fs::remove_file("cut-fault").unwrap();
    for path in ["seen-slot_b", "seen-slot_a"] {
        if path == "seen-slot_a" && fault == "behind" {
            assert!(!fs::exists(path).unwrap());
            continue;
        }
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            header.flush_lsn.to_string()
        );
        fs::remove_file(path).unwrap();
    }
}

pub(super) fn probe(call: &Value, bytes: &[u8]) {
    if fs::exists("quiet-fault").unwrap() {
        fs::write("unexpected-probe", b"").unwrap();
    }
    let op = call["operation"].as_str().unwrap();
    assert_eq!(call["volume"], id(77).to_string());
    assert_eq!(
        env::var("MOCK_COMMAND").unwrap(),
        format!("recovery-probe --slot slot_a --operation {op}")
    );
    if fs::exists("check-lock").unwrap() {
        fs::write("probing", b"").unwrap();
        let start = std::time::Instant::now();
        while fs::exists("check-lock").unwrap() {
            assert!(start.elapsed() < std::time::Duration::from_secs(15));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    // Echo the canonical bytes. Re-encoding a Value would reorder fields.
    let mut reply = br#"{"request":"#.to_vec();
    reply.extend_from_slice(bytes);
    reply.extend_from_slice(br#","seal":"#);
    reply.extend(fs::read("seal.json").unwrap());
    reply.push(b'}');
    let mut out = u32::try_from(reply.len()).unwrap().to_be_bytes().to_vec();
    out.extend(reply);
    let end = json!({"step":"recovery-probe","slot":"slot_a","operation":op,"done":true});
    writeln!(out, "{end}").unwrap();
    std::io::stderr().write_all(&out).unwrap();
}

use metrilark_ops::{
    host::{Node, cut_store},
    restore::{
        core::{
            cut_file::{Header, Manifest},
            rebase::LedgerRebase,
        },
        cp_failover::ledger_gap::LiveRecovery,
    },
};
pub(super) struct Fixture {
    pub(super) ledger: std::sync::OnceLock<cut_store::selection::Retained>,
    pub source: std::sync::OnceLock<(Node, Header, Manifest, LedgerRebase)>,
    pub pool: PgPool,
    pub plan: Option<ArchivePlan>,
    check: Option<Check>,
}

enum Check {
    Physical,
    Paged,
    Replay,
    Closed,
    StaleRebase,
    TwoRebases,
}

impl Fixture {
    pub(super) fn attach<'a>(&self, stored: cut_store::Stored<'a>) -> cut_store::Stored<'a> {
        match self.ledger.get() {
            Some(value) => stored.with_ledger(value).unwrap(),
            None => stored,
        }
    }

    pub fn operation(&self, id: Uuid) -> LiveRecovery<'_> {
        let (node, h, m, request) = self.source.get().unwrap();
        assert_eq!(request.operation_id, id);
        // A deliberately disconnected test peer can still be exiting
        // when the next operation opens its file. Bound only this handoff.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        let stored = loop {
            match cut_store::reopen(node, h, *m) {
                Err(metrilark_ops::host::HostError::Retry("slot_change_busy"))
                    if std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                result => break result.unwrap(),
            }
        };
        LiveRecovery {
            request,
            stored: self.attach(stored),
        }
    }

    // Let exactly the first helper finish after one of the two guard
    // connections has expired. Only this disposable CP database is used.
    pub async fn partial_batch(
        &self,
        db: &PgPool,
        audit: &PgPool,
        restore: &PgPool,
        endpoint: Endpoint<'_>,
        operation: Uuid,
    ) -> Uuid {
        execute(db,"CREATE FUNCTION public.step9_delay() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_catalog.pg_sleep(0.65); RETURN NEW; END $$").await;
        execute(db,"CREATE TRIGGER step9_delay AFTER INSERT ON public.ledger_restore_gap_operation FOR EACH ROW EXECUTE FUNCTION public.step9_delay()").await;
        let short_cp = self.plan.is_none();
        let short = Self::short_lived(if short_cp { audit } else { &self.pool }).await;
        let cp = Failover::new(if short_cp {
            short.clone()
        } else {
            audit.clone()
        });
        let journal = if short_cp { &self.pool } else { &short };
        fs::write("fault", "none").unwrap();
        let result = cp
            .recover_live_gap_on(
                self.operation(operation),
                journal,
                endpoint,
                self.plan.as_ref(),
                &mut CpArchiveLoader::new(restore.clone()),
                &mut CpGapWriter::new(restore.clone()),
            )
            .await;
        short.close().await;
        execute(
            db,
            "DROP TRIGGER step9_delay ON public.ledger_restore_gap_operation",
        )
        .await;
        execute(db, "DROP FUNCTION public.step9_delay()").await;
        assert!(result.is_err());
        assert_eq!(checkpoints(db).await, 3);
        assert_eq!(
            count(db, "SELECT count(*) FROM ledger_restore_gap_operation").await,
            1
        );
        assert_eq!(
            count(
                db,
                "SELECT count(*) FROM usage_adjustment WHERE reason='restore_gap'"
            )
            .await,
            1
        );
        sqlx::query_scalar("SELECT adjustment_id FROM ledger_restore_gap_operation")
            .fetch_one(db)
            .await
            .unwrap()
    }

    // Close only this fixture's transaction, after a node call starts
    // but before the operator's next periodic keepalive.
    pub async fn short_lived(pool: &PgPool) -> PgPool {
        Self::expiring(pool, false).await
    }

    pub async fn expiring(pool: &PgPool, leader: bool) -> PgPool {
        PgPoolOptions::new()
            .max_connections(2)
            .after_connect(move |conn, _| {
                Box::pin(async move {
                    // The detached worker key session stays outside a
                    // transaction, unlike the journal snapshot.
                    let setting = if leader {
                        "SET idle_session_timeout = '350ms'"
                    } else {
                        "SET idle_in_transaction_session_timeout = '350ms'"
                    };
                    sqlx::query(setting).execute(conn).await?;
                    Ok(())
                })
            })
            .connect_with((*pool.connect_options()).clone())
            .await
            .unwrap()
    }

    fn journal_options(database: &str) -> PgConnectOptions {
        PgConnectOptions::new_without_pgpass()
            .host("127.0.0.1")
            .port(env::var(PORT).unwrap().parse().unwrap())
            .username("failover")
            .database(database)
            .password(&env::var(PASSWORD).unwrap())
    }

    pub(super) fn test_sampler() -> PgConnectOptions {
        assert_eq!(env::var(CASE).as_deref(), Ok("retained"));
        let database = env::var(DATABASE).unwrap();
        let name = database.strip_prefix("step9_").unwrap();
        assert_eq!(Uuid::parse_str(name).unwrap().simple().to_string(), name);
        Self::journal_options(&database).username("budget_sampler")
    }

    pub async fn connect(db: &PgPool) -> Option<Self> {
        let case = env::var_os(CASE)?;
        let database = env::var(DATABASE).unwrap();
        if case == "physical" {
            assert_eq!(database, "metrilark_journal");
            let observer = PathBuf::from(env::var_os(OBSERVE).unwrap());
            assert!(observer.is_absolute());
            symlink(observer, "observer").unwrap();
        } else {
            let id_text = database.strip_prefix("step9_").unwrap();
            assert_eq!(
                Uuid::parse_str(id_text).unwrap().simple().to_string(),
                id_text
            );
        }
        let mut opts = Self::journal_options(&database);
        if case == "retained" {
            opts = opts.password(&env::var(retained::commit::OBSERVER).unwrap());
        }
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(opts)
            .await
            .unwrap();
        let identity: String = sqlx::query_scalar("SELECT current_database()::text")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(identity, database);
        let case = case.to_str().unwrap();
        let check = match case {
            "physical" => Some(Check::Physical),
            "pages" => Some(Check::Paged),
            "equal" | "covered" | "retained" => Some(Check::Replay),
            "old-rebase" => Some(Check::StaleRebase),
            "two-rebases" => Some(Check::TwoRebases),
            "default-child" | "long-child" | "empty" | "foreign-slot" | "wrong-volume"
            | "foreign-operation" | "stale-seal" | "missing-pause" => Some(Check::Closed),
            _ => None,
        };
        let ledger = std::sync::OnceLock::new();
        let plan = match case {
            "selected" => {
                execute(db, "DELETE FROM public.usage_open").await;
                if crate::ledger_comparison::paired() {
                    crate::ledger_comparison::register_control_project(db).await;
                }
                let (retained, plan) = Box::pin(crate::archive_run::resume(
                    &super::origin::original_node(),
                    &super::origin::original_standby(),
                    db,
                    &nodes(),
                ))
                .await;
                Box::pin(
                    metrilark_ops::host::cut_store::selection::wire::confirm_remote(
                        &nodes(),
                        id(76),
                        &retained,
                    ),
                )
                .await
                .unwrap();
                ledger.set(retained).unwrap();
                Some(plan)
            }
            "insert" => {
                execute(db, "DELETE FROM public.usage_open").await;
                Some(ArchivePlan {
                    days: vec![crate::archived_day_for(id(7), id(9))],
                    totals: BTreeMap::from([(id(7), 5)]),
                })
            }
            "hourly" if crate::ledger_comparison::paired() => {
                crate::ledger_comparison::second_project(db).await;
                // Earlier day already present before restore. No new day to load.
                crate::ledger_comparison::prior(db).await;
                None
            }
            "skip" | "hourly" => Some(ArchivePlan {
                days: vec![crate::archived_day()],
                totals: BTreeMap::from([(id(0xdead), 5)]),
            }),
            "no-archive" => None,
            _ if check.is_some() => None,
            _ => panic!("unsupported isolated fixture"),
        };
        Some(Self {
            pool,
            plan,
            check,
            source: std::sync::OnceLock::new(),
            ledger,
        })
    }

    pub fn expects_replay(&self) -> bool {
        matches!(&self.check, Some(Check::Replay | Check::Physical))
    }

    pub fn needs_confirmation(&self) -> bool {
        matches!(&self.check, Some(Check::Replay))
    }

    pub async fn check_only(
        &self,
        cp: &Failover,
        endpoint: Endpoint<'_>,
        op: &Operation,
        seal: &RecoverySeal,
        db: &PgPool,
    ) -> bool {
        use metrilark_ops::restore::cp_failover::ledger_gap::LiveInspection;
        let Some(check) = &self.check else {
            return false;
        };
        if matches!(check, Check::StaleRebase | Check::TwoRebases) {
            fs::write("seal.json", serde_json::to_vec(seal).unwrap()).unwrap();
            Box::pin(origin::refuse_old_or_ambiguous(
                self,
                cp,
                endpoint,
                op,
                db,
                matches!(check, Check::StaleRebase),
            ))
            .await;
            return true;
        }
        cp.pause_for_restore("restore_test").await.unwrap();
        if matches!(check, Check::Paged) {
            Box::pin(origin::check_pages(self, cp, endpoint, op, db)).await;
            return true;
        }
        let mut reply = seal.clone();
        if env::var(CASE).unwrap() == "stale-seal" {
            reply.continuity_id = Uuid::new_v4();
        }
        fs::write("seal.json", serde_json::to_vec(&reply).unwrap()).unwrap();
        if matches!(check, Check::Physical) {
            Box::pin(origin::check_physical(self, cp, endpoint, op, db)).await;
            return true;
        }
        let result = Box::pin(cp.inspect_live(op.operation_id, &self.pool, endpoint, None)).await;
        match check {
            Check::Physical | Check::Paged | Check::StaleRebase | Check::TwoRebases => {
                unreachable!()
            }
            // The `equal` and `covered` fixtures pass this same call on the
            // same setup, so a refusal here comes from the case's own change.
            // A stale seal and an empty journal fail the checkpoint itself;
            // the others leave the node unable to produce evidence.
            Check::Closed => {
                let case = env::var(CASE).unwrap();
                let expected = if matches!(case.as_str(), "stale-seal" | "empty") {
                    "restore_gap_checkpoint_invalid"
                } else {
                    "restore_gap_evidence_unavailable"
                };
                assert_eq!(result.err().map(|code| code.0), Some(expected), "{case}");
            }
            Check::Replay => {
                let LiveInspection::Replay { from, through } = result.unwrap() else {
                    panic!("unexpected correction");
                };
                assert_eq!(from, op.source.cp_cursor);
                assert_eq!(through, op.source.frozen_cut);
                return true;
            }
        }
        self.assert_no_gap(cp, endpoint, op).await;
        true
    }

    pub async fn check_replay(
        &self,
        cp: &Failover,
        endpoint: Endpoint<'_>,
        op: &Operation,
        restore: &PgPool,
    ) {
        assert!(
            Box::pin(cp.recover_live_gap_on(
                self.operation(op.operation_id),
                &self.pool,
                endpoint,
                None,
                &mut CpArchiveLoader::new(restore.clone()),
                &mut CpGapWriter::new(restore.clone())
            ))
            .await
            .is_err()
        );
        let list = ArchivePlan {
            days: vec![crate::archived_day()],
            totals: BTreeMap::from([(id(0xdead), 5)]),
        };
        assert!(
            Box::pin(cp.inspect_live(op.operation_id, &self.pool, endpoint, Some(&list)))
                .await
                .is_err()
        );
        self.assert_no_gap(cp, endpoint, op).await;
    }

    async fn assert_no_gap(&self, cp: &Failover, endpoint: Endpoint<'_>, op: &Operation) {
        assert!(
            Box::pin(cp.inspect_live_gap(op.operation_id, &self.pool, endpoint, None))
                .await
                .is_err()
        );
        assert!(!fs::exists("calls").unwrap());
    }

    async fn assert_locked(&self) {
        tokio::time::timeout(std::time::Duration::from_secs(6), async {
            while !fs::exists("probing").unwrap() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("probe was not reached");
        if self.plan.is_none() {
            // The real failover login closes idle transactions after 5 s.
            tokio::time::sleep(std::time::Duration::from_secs(6)).await;
        }
        for query in [
            "SELECT singleton FROM journal.journal_meta FOR UPDATE NOWAIT",
            "SELECT singleton FROM journal.ledger_position FOR UPDATE NOWAIT",
        ] {
            let err = sqlx::query(query).execute(&self.pool).await.unwrap_err();
            assert_eq!(
                err.as_database_error().unwrap().code().as_deref(),
                Some("55P03")
            );
        }
        assert!(matches!(
            CursorLead::take(&self.pool).await,
            Err(RollbackError::WorkerRunning)
        ));
        fs::remove_file("check-lock").unwrap();
    }

    pub async fn inspect(
        &self,
        cp: &Failover,
        endpoint: Endpoint<'_>,
        op: &Operation,
        expected: &ExposureSnapshot,
        seal: &RecoverySeal,
    ) -> Uuid {
        let inspect =
            || cp.inspect_live_gap(op.operation_id, &self.pool, endpoint, self.plan.as_ref());
        let actual = exposure::snapshot(&self.pool, op.target).await.unwrap();
        assert_eq!(&actual, expected);
        fs::write("seal.json", serde_json::to_vec(seal).unwrap()).unwrap();
        assert!(inspect().await.is_err());
        cp.pause_for_restore("restore_test").await.unwrap();
        if env::var("METRILARK_TEST_RESTORE_PATH").as_deref() == Ok("ordered") {
            cp.salt_check().await.unwrap();
        }
        assert!(cp.begin_gap(op, &actual, self.plan.as_ref()).await.is_err());
        for case in 0..3 {
            let mut other = seal.clone();
            match case {
                0 => other.activation_id = Uuid::new_v4(),
                1 => other.cursor.0 += 1,
                _ => other.continuity_id = Uuid::new_v4(),
            }
            fs::write("seal.json", serde_json::to_vec(&other).unwrap()).unwrap();
            assert!(inspect().await.is_err());
        }
        fs::write("seal.json", serde_json::to_vec(seal).unwrap()).unwrap();
        if self.plan.is_none() {
            for mode in [
                "unreachable",
                "nonce",
                "operation",
                "pause",
                "primary",
                "writer",
                "invalid",
                "exit",
                "extra",
            ] {
                fs::write("quiet-fault", mode).unwrap();
                assert!(inspect().await.is_err(), "{mode}");
                assert!(!fs::exists("unexpected-probe").unwrap(), "{mode}");
            }
            fs::remove_file("quiet-fault").unwrap();
        }
        let rival = CursorLead::take(&self.pool).await.unwrap();
        assert!(inspect().await.is_err());
        rival.release().await;
        let mut locked = self.pool.begin().await.unwrap();
        sqlx::query("SELECT singleton FROM journal.journal_meta FOR UPDATE")
            .execute(&mut *locked)
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(3), inspect())
                .await
                .unwrap()
                .is_err()
        );
        locked.rollback().await.unwrap();
        fs::write("check-lock", b"").unwrap();
        let (opening, ()) = tokio::join!(inspect(), self.assert_locked());
        let opening = opening.unwrap();
        CursorLead::take(&self.pool).await.unwrap().release().await;
        assert_eq!(opening.operation(), op);
        opening.exposure_id()
    }

    pub async fn refuse_drift(
        &self,
        db: &PgPool,
        cp: &Failover,
        endpoint: Endpoint<'_>,
        op: &Operation,
        restore: &PgPool,
    ) {
        let plan = self.plan.as_ref();
        assert!(cp.select_gap(op, None, plan).await.is_err());
        let mut stale = op.clone();
        stale.target.activation_id = Uuid::new_v4();
        stale.target.epoch += 1;
        assert!(cp.select_gap(&stale, None, plan).await.is_err());
        let calls = fs::read("calls").unwrap();
        let mut loader = CpArchiveLoader::new(restore.clone());
        let mut writer = CpGapWriter::new(restore.clone());
        // After the archive checkpoint an intact CP chain still cannot
        // replace a missing file on the original node.
        let accepted = self.operation(op.operation_id);
        let (node, h, _, _) = self.source.get().unwrap();
        if plan.is_none() {
            for fault in ["behind", "replaced-b"] {
                fs::write("cut-fault", fault).unwrap();
                let result = cp
                    .recover_live_gap_on(
                        self.operation(op.operation_id),
                        &self.pool,
                        endpoint,
                        plan,
                        &mut loader,
                        &mut writer,
                    )
                    .await;
                assert!(result.is_err());
                observed_fault(h, fault);
                assert_eq!(calls, fs::read("calls").unwrap());
                assert_eq!(checkpoints(db).await, 2);
                no_corrections(db).await;
            }
        }
        let path = node
            .state_dir
            .join("first-cuts")
            .join(h.operation.to_string())
            .join("body.ndjson");
        let hidden = node.state_dir.join("lost-body");
        fs::rename(&path, &hidden).unwrap();
        let resume = async || {
            cp.reopen_live_cut(op.operation_id, &self.pool, endpoint, node)
                .await
        };
        assert!(Box::pin(resume()).await.is_err());
        assert!(!path.exists());
        assert!(
            cp.recover_live_gap_on(
                accepted,
                &self.pool,
                endpoint,
                plan,
                &mut loader,
                &mut writer
            )
            .await
            .is_err()
        );
        fs::rename(&hidden, &path).unwrap();
        let restored = Box::pin(resume()).await.unwrap();
        assert_eq!(&restored.header, h);
        assert_eq!(
            restored.request.ancestry,
            self.operation(op.operation_id).request.ancestry
        );
        assert_eq!(calls, fs::read("calls").unwrap());
        assert_eq!(checkpoints(db).await, 2);
        no_corrections(db).await;
        for (pool, forward, back) in [
            (
                db,
                "UPDATE ledger_cursor SET seq=151",
                "UPDATE ledger_cursor SET seq=150",
            ),
            (
                &self.pool,
                "UPDATE journal.ledger_position SET seq=151",
                "UPDATE journal.ledger_position SET seq=150",
            ),
            (
                &self.pool,
                "UPDATE journal.journal_meta SET maint_paused_at=maint_paused_at+interval '1 second'",
                "UPDATE journal.journal_meta SET maint_paused_at=maint_paused_at-interval '1 second'",
            ),
            (
                &self.pool,
                "INSERT INTO journal.ledger_position_history(dataset_id,activation_id,epoch,txid,seq,at) SELECT dataset_id,activation_id,epoch,txid,seq,at FROM journal.ledger_position",
                "DELETE FROM journal.ledger_position_history",
            ),
        ] {
            execute(pool, forward).await;
            assert!(
                cp.recover_live_gap_on(
                    self.operation(op.operation_id),
                    &self.pool,
                    endpoint,
                    plan,
                    &mut loader,
                    &mut writer
                )
                .await
                .is_err()
            );
            assert_eq!(fs::read("calls").unwrap(), calls);
            assert_eq!(checkpoints(db).await, 2);
            no_corrections(db).await;
            execute(pool, back).await;
        }
    }

    pub async fn drift_while_preparing(
        &self,
        db: &PgPool,
        cp: &Failover,
        endpoint: Endpoint<'_>,
        operation: Uuid,
        restore: &PgPool,
    ) {
        if self.plan.is_some() {
            return;
        }
        for (pool, change, undo) in [
            (
                db,
                "UPDATE ledger_cursor SET seq=151",
                "UPDATE ledger_cursor SET seq=150",
            ),
            (
                &self.pool,
                "INSERT INTO journal.ledger_position_history(dataset_id,activation_id,epoch,txid,seq,at) SELECT dataset_id,activation_id,epoch,txid,seq,at FROM journal.ledger_position",
                "DELETE FROM journal.ledger_position_history",
            ),
        ] {
            fs::write("fault", "Prepare-drift").unwrap();
            let drift = async {
                while !fs::exists("preparing").unwrap() {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                execute(pool, change).await;
                fs::remove_file("preparing").unwrap();
            };
            let mut loader = CpArchiveLoader::new(restore.clone());
            let mut writer = CpGapWriter::new(restore.clone());
            let apply = cp.recover_live_gap_on(
                self.operation(operation),
                &self.pool,
                endpoint,
                None,
                &mut loader,
                &mut writer,
            );
            let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(12), async {
                tokio::join!(apply, drift)
            })
            .await
            .unwrap();
            assert!(result.is_err());
            assert_eq!(checkpoints(db).await, 3);
            no_corrections(db).await;
            execute(pool, undo).await;
        }
    }
}

pub(super) async fn archive_pin(db: &PgPool, plan: Option<&ArchivePlan>) -> Option<ReceiptRef> {
    assert_eq!(
        count(
            db,
            "SELECT count(*) FROM operator_event WHERE details->>'helper'='ledger_archive_load'"
        )
        .await,
        plan.map_or(0, |p| i64::try_from(p.days.len()).unwrap())
    );
    let entry:Value=sqlx::query_scalar("SELECT details FROM operator_event WHERE action='restore.run' AND details->>'step'='9' AND details->'result'->'stage'->>'kind'='loaded'")
        .fetch_one(db).await.unwrap();
    let pin: Option<ReceiptRef> =
        serde_json::from_value(entry["result"]["stage"]["archive"].clone()).unwrap();
    assert_eq!(pin.is_some(), plan.is_some());
    pin
}

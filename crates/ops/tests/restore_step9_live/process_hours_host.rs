//! Only the disposable container installs the test node. The operator
//! writes fixtures in its own scratch directory, never in system paths.
use super::*;
use metrilark_ops::restore::core::host_record::HostRecord;
use metrilark_ops::restore::verify::ledger::transport::LiveCheckpoint;

async fn exchange(stage: &str) {
    fs::write(format!("host-{stage}.ready"), "ok").unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(12), async {
        while !fs::exists(format!("host-{stage}.done")).unwrap() {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
}

pub(super) async fn exercise(
    files: &Files,
    admin: &PgPool,
    op: &Operation,
    exposure: ReceiptRef,
    status: Uuid,
    snapshot: &LedgerSnapshot,
) {
    let database = install(files, admin, op, false).await;
    let full = crate::ledger_comparison::paired();
    let list = (!full).then(plan);
    let endpoint = Endpoint::Local(Slot::A);
    let operation = op.operation_id;
    let initial = Failover::new(login(admin, "cp_failover").await);
    if env::var("METRILARK_TEST_LOST_RECEIPT").as_deref() == Ok("yes") {
        Box::pin(lose_completion(admin, &initial, snapshot, endpoint)).await;
        return;
    }
    let verified = if full {
        Some(Box::pin(observe(admin, &initial, snapshot)).await)
    } else {
        None
    };
    let (input, first) = if let Some((observation, archive, captured)) = &verified {
        let analytics = crate::ledger_comparison::analytics("normal");
        let (first, details) =
            Box::pin(observation.confirm_on(&initial, None, endpoint, &archive.store, &analytics))
                .await
                .unwrap();
        assert_eq!(first.encode().unwrap().1, *captured);
        assert_eq!(details["archive_days"], 1);
        assert_eq!(details["sealed_rows"], 1);
        // Both corrections for this project overlap one restored hour.
        assert_eq!(details["analytics_checked"], 1);
        let drift = crate::ledger_comparison::analytics("drift");
        assert!(matches!(
            Box::pin(observation.confirm_on(&initial, None, endpoint, &archive.store, &drift))
                .await,
            Err(metrilark_ops::restore::verify::Outcome::Failed {
                code: "ledger_clickhouse_mismatch",
                ..
            })
        ));
        (observation.inventory(), first)
    } else {
        let input = inventory(snapshot);
        let first = initial
            .check_live_hours_on(operation, list.as_ref(), &input, endpoint)
            .await
            .unwrap();
        (input, first)
    };
    let (bytes, pin) = first.encode().unwrap();
    assert_eq!(
        first,
        LiveCheckpoint::resume(&bytes, pin, op, exposure, status, input.scope_pin).unwrap()
    );
    assert_eq!(
        count(
            admin,
            "SELECT count(*) FROM operator_event WHERE details->>'step'='9.hours'"
        )
        .await,
        2
    );
    sqlx::query("ALTER ROLE ledger_writer NOLOGIN")
        .execute(admin)
        .await
        .unwrap();
    let restart = Failover::new(login(admin, "cp_failover").await);
    let again = async || {
        restart
            .check_live_hours_on(operation, list.as_ref(), &input, endpoint)
            .await
    };
    exchange("read").await;
    if let Some((observed, archive, _)) = &verified {
        let analytics = crate::ledger_comparison::analytics("normal");
        let check = async || {
            Box::pin(observed.confirm_on(&restart, None, endpoint, &archive.store, &analytics))
                .await
        };
        archive.change(crate::archive_http::Fault::Missing);
        assert!(Box::pin(check()).await.is_err());
        archive.change(crate::archive_http::Fault::None);
        assert_eq!(Box::pin(check()).await.unwrap().0, first);
    }
    assert_eq!(again().await.unwrap(), first);
    let cold = async || {
        restart
            .resume_live_hours_on(operation, list.as_ref(), endpoint)
            .await
    };
    assert_eq!(cold().await.unwrap(), first);
    if full {
        // Both confirmations must come from the second event. No operator
        // or archive fallback may repair a missing or substituted pin.
        let (key,saved):(Uuid,Value)=sqlx::query_as("SELECT id,details FROM operator_event WHERE details->>'step'='9.hours' AND details->'result' ? 'checkpoint'").fetch_one(admin).await.unwrap();
        let body = serde_json::to_string(&saved).unwrap();
        for field in [
            "sealed_usage",
            "exclusions",
            "ledger_writer",
            "archive_digests",
            "production_environments",
        ] {
            assert!(!body.contains(field));
        }
        let write = async |details: Value| {
            crate::pg_rows::replace_event_details(admin, key, &details).await;
        };
        for field in ["scope", "manifest", "omitted", "null", "extra"] {
            let mut damaged = saved.clone();
            let result = &mut damaged["result"];
            match field {
                "omitted" => {
                    result.as_object_mut().unwrap().remove("observed");
                }
                "null" => result["observed"] = Value::Null,
                "extra" => result["observed"]["hours"] = json!(123),
                _ => result["observed"][field] = json!(vec![25u8; 32]),
            }
            write(damaged).await;
            assert!(cold().await.is_err(), "{field}");
            assert!(again().await.is_err(), "{field}");
            assert!(
                Box::pin(restart.compare_live_hours_on(operation, None, endpoint))
                    .await
                    .is_err()
            );
        }
        write(saved).await;
        assert_eq!(cold().await.unwrap(), first);
    }
    for stage in ["inventory", "digest", "receipt"] {
        exchange(stage).await;
        assert!(cold().await.is_err(), "{stage}");
        assert!(again().await.is_err(), "{stage}");
    }
    exchange("inventory-back").await;
    assert_eq!(cold().await.unwrap(), first);
    for stage in ["missing", "damaged", "volume"] {
        exchange(stage).await;
        assert!(again().await.is_err(), "{stage}");
        assert!(cold().await.is_err(), "{stage}");
    }
    exchange("restore").await;
    assert_eq!(cold().await.unwrap(), first);
    assert_eq!(again().await.unwrap(), first);
    assert_eq!(
        count(
            admin,
            "SELECT count(*) FROM operator_event WHERE details->>'step'='9.hours'"
        )
        .await,
        2
    );
    if full {
        let day = crate::fixture_day().pred_opt().unwrap();
        let (history, _) = crate::archive_http::history(&snapshot.request, &[day]);
        let reopen = async || {
            restart
                .reopen_live_archive(operation, &history, crate::fixture_hour(5))
                .await
        };
        assert_eq!(Box::pin(reopen()).await.unwrap().pin().from, day);
        let (key, saved): (Uuid, Value) = sqlx::query_as(
            "SELECT id,details FROM operator_event WHERE details->>'step'='9.archive'",
        )
        .fetch_one(admin)
        .await
        .unwrap();
        for field in ["from", "through", "manifest_sha256"] {
            let mut damaged = saved.clone();
            damaged["result"]["ledger"][field] = if field == "manifest_sha256" {
                json!(vec![25u8; 32])
            } else {
                json!(crate::fixture_day())
            };
            crate::pg_rows::replace_event_details(admin, key, &damaged).await;
            assert!(cold().await.is_err(), "{field}");
            assert!(Box::pin(reopen()).await.is_err(), "{field}");
            assert!(again().await.is_err(), "{field}");
        }
        crate::pg_rows::replace_event_details(admin, key, &saved).await;
        assert_eq!(cold().await.unwrap(), first);
        let archive = &verified.as_ref().unwrap().1;
        Box::pin(comparison_cases(&restart, operation, archive)).await;
        Box::pin(resume::check(admin, &database, operation, pin)).await;
        Box::pin(interrupt_comparison(&restart, archive, operation, admin)).await;
    } else {
        // Even a new organization without projects changes the frozen scope.
        crate::ledger_comparison::empty_organization(admin).await;
        assert!(
            restart
                .restore_organizations()
                .await
                .unwrap()
                .contains(&crate::id(17))
        );
        assert!(cold().await.is_err());
        assert!(again().await.is_err());
    }
}

async fn observe(
    admin: &PgPool,
    cp: &Failover,
    snapshot: &LedgerSnapshot,
) -> (
    ledger::LiveObservation,
    crate::archive_http::Archive,
    ReceiptRef,
) {
    let day = crate::fixture_day().pred_opt().unwrap();
    let archive = crate::archive_http::Archive::bound(day, &snapshot.request);
    let node = origin::original_node();
    let copy = Box::pin(crate::archive_http::reopen(
        &node,
        &snapshot.request,
        &[day],
        &archive.store,
    ))
    .await
    .unwrap();
    let operation = snapshot.request.operation_id;
    let mut foreign = snapshot.request.clone();
    foreign.dataset_id = Uuid::new_v4();
    assert!(
        Box::pin(crate::archive_http::reopen(
            &node,
            &foreign,
            &[day],
            &archive.store
        ))
        .await
        .is_err()
    );
    assert!(cp.pin_live_archive(Uuid::new_v4(), &copy).await.is_err());
    for _ in 0..2 {
        cp.pin_live_archive(snapshot.request.operation_id, &copy)
            .await
            .unwrap();
    }
    assert_eq!(
        count(
            admin,
            "SELECT count(*) FROM operator_event WHERE details->>'step'='9.archive'"
        )
        .await,
        1
    );
    let different =
        crate::archive_http::selected(&snapshot.request, &[day.pred_opt().unwrap(), day]).await;
    assert!(
        Box::pin(crate::archive_http::reopen(
            &node,
            &snapshot.request,
            &[day.pred_opt().unwrap(), day],
            &archive.store
        ))
        .await
        .is_err()
    );
    let (other, _) =
        crate::archive_http::history(&snapshot.request, &[day.pred_opt().unwrap(), day]);
    assert!(
        cp.reopen_live_archive(operation, &other, crate::fixture_hour(5))
            .await
            .is_err()
    );
    let (history, _) = crate::archive_http::history(&snapshot.request, &[day]);
    let reopened = cp
        .reopen_live_archive(operation, &history, crate::fixture_hour(5))
        .await
        .unwrap();
    assert_eq!(reopened.pin(), copy.copy().pin());
    let copy = reopened;
    let endpoint = Endpoint::Local(Slot::A);
    assert!(
        Box::pin(cp.collect_live_hours_on(operation, None, different.copy(), endpoint))
            .await
            .is_err()
    );
    assert!(
        Box::pin(cp.collect_live_hours_on(operation, Some(&plan()), &copy, endpoint))
            .await
            .is_err()
    );
    assert!(
        cp.resume_live_hours_on(operation, None, endpoint)
            .await
            .is_err()
    );
    assert_eq!(
        count(
            admin,
            "SELECT count(*) FROM operator_event WHERE details->>'step'='9.hours'"
        )
        .await,
        0
    );
    // The operator starts with just the CP login, operation id and the two
    // immutable fixture backup manifests. No usage rows, windows or secrets.
    let captured = Box::pin(resume::collect(admin, operation, &history)).await;
    assert!(
        Box::pin(cp.collect_live_hours_on(operation, None, &copy, endpoint))
            .await
            .is_err()
    );
    // Separate test oracle, opened only after the new pair is durable.
    // Its complete projection must produce exactly the same scope and pin.
    let writer = login(admin, "ledger_writer").await;
    let control = restore_capture::capture_inventory(&writer, &snapshot.request, day, day)
        .await
        .unwrap();
    writer.close().await;
    assert_eq!(control.capture().digest, snapshot.cp_receipt.digest);
    assert_eq!(control.exclusions().len(), 1);
    let excluded = &control.exclusions()[0];
    assert_eq!(
        excluded.reason,
        metrilark_metering::ReconcileExclusion::RestoreGapVersusClickhouse
    );
    assert_eq!(
        (excluded.organization_id, excluded.project_id),
        (Some(id(7)), Some(id(8)))
    );
    let observed = ledger::LiveObservation::prepare(
        cp,
        &archive.store,
        &copy,
        control,
        snapshot.source.clone(),
        snapshot.window.clone(),
    )
    .await
    .unwrap();
    (observed, archive, captured)
}

async fn install_comparison(stage: &str, uid: u32, database: &str, archive: u16) {
    let port: u16 = env::var("METRILARK_TEST_ANALYTICS_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let config = json!({
        "archive_port": archive, "analytics_port": port, "database": database, "uid": uid
    });
    fs::write("compare.json", serde_json::to_vec(&config).unwrap()).unwrap();
    exchange(stage).await;
}

async fn comparison_cases(cp: &Failover, operation: Uuid, archive: &crate::archive_http::Archive) {
    use crate::archive_http::Fault;
    let profile = async |stage: &str, uid, database: &str| {
        install_comparison(stage, uid, database, archive.port()).await;
    };
    let run = async || {
        Box::pin(cp.compare_live_hours_on(operation, None, Endpoint::Local(Slot::A))).await
    };
    assert!(Box::pin(run()).await.is_err());
    profile("collision", 22002, "normal").await;
    assert!(Box::pin(run()).await.is_err());
    profile("drift", 22003, "drift").await;
    assert_eq!(
        Box::pin(run()).await.unwrap_err().0,
        "ledger_clickhouse_mismatch"
    );
    profile("compare", 22003, "normal").await;
    let expected = json!({"archive_days":1,"sealed_rows":1,"analytics_checked":1});
    assert_eq!(Box::pin(run()).await.unwrap(), expected);
    let (reached, resume) = archive.hold_final_read();
    let swap = async {
        tokio::time::timeout(std::time::Duration::from_secs(12), reached)
            .await
            .unwrap()
            .unwrap();
        profile("swap", 22003, "drift").await;
        resume.send(()).unwrap();
    };
    let (swapped, ()) = tokio::join!(Box::pin(run()), Box::pin(swap));
    assert!(swapped.is_err());
    profile("back", 22003, "normal").await;
    for failure in [
        Fault::MissingCopy,
        Fault::ChangedCopy,
        Fault::LostVersion,
        Fault::WrongVersion,
        Fault::Missing,
        Fault::Manifest,
        Fault::Changed,
        Fault::History,
    ] {
        archive.change(failure);
        assert!(Box::pin(run()).await.is_err(), "{failure:?}");
    }
    archive.change(Fault::None);
    assert_eq!(Box::pin(run()).await.unwrap(), expected);
}

async fn interrupt_comparison(
    cp: &Failover,
    archive: &crate::archive_http::Archive,
    operation: Uuid,
    admin: &PgPool,
) {
    let run = async || {
        Box::pin(cp.compare_live_hours_on(operation, None, Endpoint::Local(Slot::A))).await
    };
    let (reached, resume) = archive.hold_final_read();
    tokio::select! {
        result=Box::pin(run())=>panic!("comparison finished before interruption {result:?}"),
        result=tokio::time::timeout(std::time::Duration::from_secs(12),reached)=>{result.unwrap().unwrap();}
    }
    // Dropping the supervisor must not require another worker or a new pin.
    resume.send(()).unwrap();
    assert_eq!(Box::pin(run()).await.unwrap()["analytics_checked"], 1);
    let (reached, resume) = archive.hold_final_read();
    let replace_pause = async {
        tokio::time::timeout(std::time::Duration::from_secs(12), reached)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(4),
            cp.pause_for_restore("restore_test"),
        )
        .await
        .unwrap()
        .unwrap();
        resume.send(()).unwrap();
    };
    let (answer, ()) = tokio::join!(Box::pin(run()), Box::pin(replace_pause));
    assert!(answer.is_err());
    assert!(Box::pin(run()).await.is_err());
    assert_eq!(
        count(
            admin,
            "SELECT count(*) FROM operator_event WHERE details->>'step'='9.hours'"
        )
        .await,
        2
    );
    assert_eq!(
        count(
            admin,
            "SELECT count(*) FROM operator_event WHERE details->>'step'='9.archive'"
        )
        .await,
        1
    );
}

// Interrupt the last audit transaction after the actor has already
// published the pair. A subsequent call must not adopt orphan files.
async fn lose_completion(
    admin: &PgPool,
    initial: &Failover,
    snapshot: &LedgerSnapshot,
    endpoint: Endpoint<'_>,
) {
    let list = plan();
    let input = inventory(snapshot);
    let operation = input.request.operation_id;
    let change = env::var("METRILARK_TEST_CHANGED_ORG").as_deref() == Ok("yes");
    let copy = if crate::ledger_comparison::paired() {
        let day = crate::fixture_day().pred_opt().unwrap();
        let node = origin::original_node();
        let archive = crate::archive_http::Archive::bound(day, &snapshot.request);
        let copy = Box::pin(crate::archive_http::reopen(
            &node,
            &snapshot.request,
            &[day],
            &archive.store,
        ))
        .await
        .unwrap();
        Box::pin(initial.pin_live_archive(operation, &copy))
            .await
            .unwrap();
        Some(copy)
    } else {
        None
    };
    let run = async |cp: &Failover| {
        if let Some(copy) = &copy {
            return Box::pin(cp.collect_live_hours_on(operation, None, copy.copy(), endpoint))
                .await;
        }
        Box::pin(cp.check_live_hours_on(operation, Some(&list), &input, endpoint)).await
    };
    if change {
        assert!(copy.is_some());
        // Hold the worker read in the disposable DB. Wait for the database
        // to confirm the exact worker is blocked before committing the change.
        let blocker = PgPool::connect_with((*admin.connect_options()).clone())
            .await
            .unwrap();
        let mut tx = blocker.begin().await.unwrap();
        sqlx::query("LOCK TABLE public.usage_ledger IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *tx)
            .await
            .unwrap();
        let interfere = async {
            tokio::time::timeout(std::time::Duration::from_secs(8),async {
                loop{
                    let waiting:bool=sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_stat_activity WHERE usename='ledger_writer' AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))").fetch_one(&mut *tx).await.unwrap();
                    if waiting{break;}
                    sqlx::query("SELECT pg_stat_clear_snapshot()").execute(&mut *tx).await.unwrap();
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                crate::ledger_comparison::empty_organization(admin).await;
                tx.commit().await.unwrap();
            }).await.unwrap();
        };
        let (reply, ()) = tokio::join!(Box::pin(run(initial)), Box::pin(interfere));
        assert!(reply.is_err());
        assert!(
            initial
                .restore_organizations()
                .await
                .unwrap()
                .contains(&crate::id(17))
        );
        fs::write("organization-changed", "ok").unwrap();
        blocker.close().await;
    } else {
        crate::execute(admin, "CREATE FUNCTION public.reject_completion() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'fixture completion unavailable'; END $$").await;
        crate::execute(admin, "CREATE TRIGGER reject_completion BEFORE INSERT ON public.operator_event FOR EACH ROW WHEN (NEW.details->>'step'='9.hours' AND NEW.details->'result' ? 'checkpoint') EXECUTE FUNCTION public.reject_completion()").await;
        assert!(Box::pin(run(initial)).await.is_err());
    }
    let events = async || {
        count(
            admin,
            "SELECT count(*) FROM operator_event WHERE details->>'step'='9.hours'",
        )
        .await
    };
    assert_eq!(events().await, 1);
    exchange("lost").await;
    if !change {
        crate::execute(
            admin,
            "DROP TRIGGER reject_completion ON public.operator_event",
        )
        .await;
        crate::execute(admin, "DROP FUNCTION public.reject_completion()").await;
    }
    let restarted = Failover::new(login(admin, "cp_failover").await);
    assert!(Box::pin(run(&restarted)).await.is_err());
    assert!(
        Box::pin(restarted.resume_live_hours_on(
            operation,
            copy.is_none().then_some(&list),
            endpoint
        ))
        .await
        .is_err()
    );
    assert_eq!(events().await, 1);
    assert_eq!(
        count(
            admin,
            "SELECT count(*) FROM maintenance_pause WHERE job='reports'"
        )
        .await,
        1
    );
    exchange("orphan").await;
}

async fn install(files: &Files, admin: &PgPool, op: &Operation, registered: bool) -> String {
    assert_eq!(std::env::consts::OS, "linux");
    assert!(rustix::process::geteuid().is_root());
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(admin)
        .await
        .unwrap();
    let host = if registered {
        origin::original_node().record().unwrap().unwrap()
    } else {
        HostRecord::bootstrap(
            op.target.dataset_id,
            id(77),
            op.target.activation_id,
            &hex(&[7; 32]),
        )
    };
    fs::write("host.record", host.encode()).unwrap();
    fs::write(
        "recovery.json",
        serde_json::to_vec(&json!({
            // The harness gives the sampler's secret to 22002:22002.
            "version":2,"slot":"slot_a","environment":"test",
            "sampler_uid":22002,"sampler_gid":22002,
            "ledger":{"host":"127.0.0.1","port":5432,"database":database},
            "sampler":{"host":"127.0.0.1","port":5444,"database":env::var("METRILARK_TEST_STEP9_DATABASE").unwrap()}
        }))
        .unwrap(),
    )
    .unwrap();
    let slot = PathBuf::from("staged")
        .join(op.target.dataset_id.to_string())
        .join(op.operation_id.to_string());
    fs::create_dir_all(&slot).unwrap();
    for file in fs::read_dir(&files.slot).unwrap() {
        let file = file.unwrap();
        assert!(file.file_type().unwrap().is_file());
        assert!(
            !file
                .file_name()
                .to_str()
                .unwrap()
                .starts_with("seed_verification")
        );
        fs::copy(file.path(), slot.join(file.file_name())).unwrap();
    }
    exchange("install").await;

    database
}

async fn collection_events(db: &PgPool) -> Vec<(Uuid, Value)> {
    sqlx::query_as("SELECT id,details FROM operator_event ORDER BY id")
        .fetch_all(db)
        .await
        .unwrap()
}

async fn interrupted_reservation(
    db: &PgPool,
    installed: &origin::preflight::Installed,
    operation: Uuid,
    before: &[(Uuid, Value)],
) {
    assert_eq!(
        env::var("METRILARK_TEST_ISOLATED_SELECTION").as_deref(),
        Ok("yes")
    );
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .unwrap();
    assert!(database.starts_with("salt_rotator_billing_"));
    assert_eq!(database, crate::variable("DATABASE").unwrap());
    assert!(before.iter().all(|(_, row)| row["step"] != "9.hours"));
    fs::write("worker-guard", b"").unwrap();
    fs::write("commit-drop", "after-a").unwrap();
    installed.collect_hours(operation, false).await;
    assert_eq!(fs::read_to_string("commit-hit").unwrap(), "after-a");
    for file in ["commit-hit", "commit-drop", "worker-guard"] {
        fs::remove_file(file).unwrap();
    }
    let pending = collection_events(db).await;
    let (reservation, details) = pending.last().unwrap();
    assert_eq!(&pending[..pending.len() - 1], before);
    assert_eq!(details["step"], "9.hours");
    assert_eq!(details["result"]["operation_id"], json!(operation));
    assert!(details["result"]["archive"].is_array());
    assert!(details["result"].get("checkpoint").is_none());
    fs::write("compare-interrupt", "version").unwrap();
    installed.collect_hours(operation, false).await;
    assert_eq!(collection_events(db).await, pending);
    installed.hours(operation, None).await;
    assert_eq!(collection_events(db).await, pending);
    assert_eq!(fs::read_to_string("compare-interrupt").unwrap(), "version");
    fs::remove_file("compare-interrupt").unwrap();
    assert!(fs::read(reader::SESSION_CALLS).unwrap().is_empty());

    // Reset only this fixture's exact pending event to branch into the
    // completion scenario. The operator has no reset or takeover path.
    let mut tx = db.begin().await.unwrap();
    let reset = crate::pg_rows::delete_exact_event(&mut tx, &database, *reservation, details).await;
    assert_eq!(reset, 1);
    let restored =
        sqlx::query_as::<_, (Uuid, Value)>("SELECT id,details FROM operator_event ORDER BY id")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
    assert_eq!(restored, before);
    tx.commit().await.unwrap();
    writeln!(
        std::io::stdout().lock(),
        "lost hourly reservation reply passed"
    )
    .unwrap();
}

async fn installed_collection(db: &PgPool, operation: Uuid, port: u16, day: chrono::NaiveDate) {
    assert_eq!(operation, id(76));
    let installed = origin::preflight::Installed::open_audit(db, port).await;
    let events = async || collection_events(db).await;
    let server = Box::pin(installed.audit_loopback(
        operation,
        async |op| installed.collect_hours(op, false).await,
        &events,
    ))
    .await;
    let before = events().await;
    installed.collect_hours(id(977), false).await;
    fs::write(
        "compare-target",
        metrilark_metering::archive::object_key(day),
    )
    .unwrap();
    fs::write("compare-interrupt", "version").unwrap();
    installed.collect_hours(operation, false).await;
    assert_eq!(fs::read_to_string("compare-hit").unwrap(), "version");
    fs::remove_file("compare-hit").unwrap();
    assert_eq!(events().await, before);

    fs::write("worker-guard", b"").unwrap();
    fs::write("commit-drop", "before-b").unwrap();
    installed.collect_hours(operation, false).await;
    assert_eq!(fs::read_to_string("commit-hit").unwrap(), "before-b");
    for file in ["commit-hit", "commit-drop", "worker-guard"] {
        fs::remove_file(file).unwrap();
    }
    assert_eq!(events().await, before);
    fs::File::create_new(reader::SESSION_CALLS).unwrap();
    Box::pin(interrupted_reservation(db, &installed, operation, &before)).await;
    let lose_reply = env::var("METRILARK_TEST_RESTORE_PATH").as_deref() == Ok("ordered");
    if lose_reply {
        fs::write("worker-guard", b"").unwrap();
        fs::write("collection-drop", "after-a").unwrap();
    }
    installed.collect_hours(operation, !lose_reply).await;
    if lose_reply {
        assert!(!fs::exists("collection-drop").unwrap());
        assert_eq!(fs::read_to_string("commit-hit").unwrap(), "after-a");
        for file in ["commit-hit", "commit-drop", "worker-guard"] {
            fs::remove_file(file).unwrap();
        }
    }
    let complete = events().await;
    assert_eq!(complete.len(), before.len() + 2);
    assert!(before.iter().all(|row| complete.contains(row)));
    let hours: Vec<_> = complete
        .iter()
        .filter(|(_, row)| row["step"] == "9.hours")
        .collect();
    assert_eq!(hours.len(), 2);

    assert_eq!(hours[1].1["result"]["reservation"], json!(hours[0].0));
    assert!(hours[1].1["result"]["checkpoint"].is_string());
    fs::write("compare-interrupt", "version").unwrap();
    installed.collect_hours(operation, false).await;
    assert_eq!(events().await, complete);
    assert_eq!(fs::read_to_string("compare-interrupt").unwrap(), "version");
    fs::remove_file("compare-interrupt").unwrap();
    assert_eq!(fs::read(reader::SESSION_CALLS).unwrap(), b"x");
    fs::remove_file(reader::SESSION_CALLS).unwrap();
    if lose_reply {
        writeln!(
            std::io::stdout().lock(),
            "lost hourly completion reply passed"
        )
        .unwrap();
    }
    fs::remove_file("compare-target").unwrap();
    if let Some(server) = server {
        origin::preflight::stop_loopback(server).await;
        installed.collect_hours(operation, false).await;
        assert_eq!(events().await, complete);
        writeln!(std::io::stdout().lock(), "loopback OpenSSH Hours passed").unwrap();
    }
    drop(installed);
    crate::login(db, "cp_failover").await.close().await;
    writeln!(
        std::io::stdout().lock(),
        "installed hourly collection passed"
    )
    .unwrap();
}

pub(in super::super) async fn selected(
    files: &Files,
    db: &PgPool,
    op: &Operation,
    f: &live::Fixture,
    peers: &SshNodes,
    seen: &ledger::LiveObservation,
    exposure: ReceiptRef,
) {
    fs::write("selected-hours", b"").unwrap();
    let _database = install(files, db, op, true).await;
    let id = op.operation_id;
    let cp = Failover::new(login(db, "cp_failover").await);
    let stored = f.operation(id).stored;
    let plan = f.plan.as_ref().unwrap();
    let copy = f.ledger.get().unwrap().copy();
    let legacy = Endpoint::Remote(peers, Slot::A);
    let audit = async || {
        count(
            db,
            "SELECT count(*) FROM operator_event WHERE details->>'step'='9.hours'",
        )
        .await
    };
    assert!(
        Box::pin(cp.collect_live_hours_on(id, Some(plan), copy, legacy))
            .await
            .is_err()
    );
    assert!(
        Box::pin(cp.collect_registered_hours(&stored, peers, None))
            .await
            .is_err()
    );
    let capture = async || Box::pin(cp.collect_registered_hours(&stored, peers, Some(plan))).await;
    // An unbound selection must not authorize even the initial reservation.
    let (key, saved): (Uuid, Value) =
        sqlx::query_as("SELECT id,details FROM operator_event WHERE details->>'step'='9.archive'")
            .fetch_one(db)
            .await
            .unwrap();
    let mut unbound = saved.clone();
    unbound["result"]
        .as_object_mut()
        .unwrap()
        .remove("readback")
        .unwrap();
    let replace = async |details: &Value| {
        let changed = crate::pg_rows::replace_event_details(db, key, details).await;
        assert_eq!(changed, 1);
    };
    replace(&unbound).await;
    assert!(capture().await.is_err());
    assert_eq!(audit().await, 0);
    replace(&saved).await;
    fs::write("commit-drop", "before-b").unwrap();
    assert!(capture().await.is_err());
    fs::remove_file("commit-drop").unwrap();
    assert_eq!(fs::read_to_string("commit-hit").unwrap(), "before-b");
    fs::remove_file("commit-hit").unwrap();
    assert_eq!(audit().await, 0);
    let port = env::var(crate::archive_run::PORT).unwrap().parse().unwrap();
    Box::pin(installed_collection(db, id, port, copy.pin().from)).await;
    exchange("read").await;
    let result = Box::pin(cp.resume_registered_hours(&stored, peers, Some(plan)))
        .await
        .unwrap();
    let (bytes, pin) = result.encode().unwrap();
    let source = files
        .store()
        .read_prearchive(id, op.target, exposure)
        .unwrap();
    assert_eq!(
        result,
        LiveCheckpoint::resume(
            &bytes,
            pin,
            op,
            exposure,
            source.live_window.unwrap(),
            seen.inventory().scope_pin
        )
        .unwrap()
    );
    assert_eq!(audit().await, 2);
    assert!(capture().await.is_err());
    let restart = Failover::new(login(db, "cp_failover").await);
    let resume =
        async || Box::pin(restart.resume_registered_hours(&stored, peers, Some(plan))).await;
    assert!(
        Box::pin(restart.resume_live_hours_on(id, Some(plan), legacy))
            .await
            .is_err()
    );
    assert_eq!(resume().await.unwrap(), result);
    fs::rename("store-standby", "missing-standby").unwrap();
    assert!(resume().await.is_err());
    fs::rename("missing-standby", "store-standby").unwrap();
    assert_eq!(resume().await.unwrap(), result);
    assert_eq!(audit().await, 2);
    // The operator has only the registered profile, never a comparison password.
    assert!(env::var_os("METRILARK_TEST_ANALYTICS_KEY").is_none());
    let clients = crate::archive_bucket::Clients::new(port);
    let compare =
        async || Box::pin(restart.compare_registered_hours(&stored, peers, &clients.archive)).await;
    assert!(
        Box::pin(restart.compare_live_hours_on(id, Some(plan), legacy))
            .await
            .is_err()
    );
    assert!(
        Box::pin(restart.resume_registered_hours(&stored, peers, None))
            .await
            .is_err()
    );
    assert!(compare().await.is_err());
    install_comparison("drift", 22003, "drift", port).await;
    assert_eq!(compare().await.unwrap_err().0, "ledger_clickhouse_mismatch");
    install_comparison("compare", 22003, "normal", port).await;
    let expected = json!({"archive_days":14,"sealed_rows":3,"analytics_checked":1});
    assert_eq!(compare().await.unwrap(), expected);
    let wrong = crate::archive_bucket::Bucket::start();
    let empty = crate::archive_bucket::Clients::new(wrong.port);
    assert!(
        Box::pin(restart.compare_registered_hours(&stored, peers, &empty.archive))
            .await
            .is_err()
    );
    // The operator reads only the two loaded days. Interrupt the independent
    // service on an older day to ensure the failure occurs inside comparison.
    fs::write(
        "compare-target",
        metrilark_metering::archive::object_key(copy.pin().from),
    )
    .unwrap();
    for fault in ["version", "disconnect", "before-a", "after-b"] {
        fs::write("compare-interrupt", fault).unwrap();
        let err = compare().await.unwrap_err();
        assert_eq!(fs::read_to_string("compare-hit").unwrap(), fault);
        fs::remove_file("compare-hit").unwrap();
        match fault {
            "disconnect" => fs::rename("missing-standby", "store-standby").unwrap(),
            "version" => assert_eq!(err.0, "ledger_archive_incomplete"),
            _ => {
                fs::remove_file("commit-drop").unwrap();
                assert_eq!(fs::read_to_string("commit-hit").unwrap(), fault);
                fs::remove_file("commit-hit").unwrap();
            }
        }
        assert_eq!(audit().await, 2);
        assert_eq!(compare().await.unwrap(), expected);
    }
    assert_eq!(resume().await.unwrap(), result);
    assert_eq!(audit().await, 2);
    let (key, saved): (Uuid, Value) = sqlx::query_as(
        "SELECT id,details FROM operator_event WHERE details->>'helper'='ledger_archive_load' ORDER BY id LIMIT 1",
    ).fetch_one(db).await.unwrap();
    let replace = async |details: &Value| {
        let changed = crate::pg_rows::replace_event_details(db, key, details).await;
        assert_eq!(changed, 1);
    };
    for field in [
        "helper",
        "object_key",
        "usage_projection",
        "sha256",
        "skipped",
    ] {
        let mut bad = saved.clone();
        bad[field] = if field == "skipped" {
            json!(7)
        } else {
            json!("changed")
        };
        replace(&bad).await;
        assert!(compare().await.is_err(), "{field}");
        replace(&saved).await;
        assert_eq!(audit().await, 2);
    }
    assert_eq!(compare().await.unwrap(), expected);
    writeln!(std::io::stdout().lock(), "registered hours replay passed").unwrap();
}

//! Two disposable captures of the same ledger cut. The first fixes the
//! independent inventory. Only the second supplies the artifact bytes.
use super::*;
#[path = "process_hours_audit.rs"]
mod audit;
#[path = "process_hours_host.rs"]
pub(super) mod host;
pub(super) use audit::plan;
#[path = "supervised.rs"]
pub(crate) mod supervised;
use metrilark_ingestion::budget_sampler::seed::sink_actor::verification::{Part, send_section};
use metrilark_ops::restore::verify::ledger::{
    self, LedgerSnapshot, WorkerSection, scope_digest,
    transport::{Inventory, LiveReplay, read_pinned, worker_parts},
};

fn inventory(snapshot: &LedgerSnapshot) -> Inventory {
    Inventory {
        request: snapshot.request.clone(),
        required_cut: snapshot.required_cut,
        scope_pin: snapshot.scope_pin,
        window: snapshot.window.clone(),
        archive_from: snapshot.archive_from,
        archive_through: snapshot.archive_through,
        archive_digests: snapshot.archive_digests.clone(),
        sealed_usage: snapshot.sealed_usage.clone(),
        organizations: snapshot.organizations.clone(),
        exclusions: snapshot.exclusions.clone(),
    }
}

fn first_observation(
    capture: restore_capture::Capture,
    source: &HeldSource,
    window: &WindowConsistency,
) -> LedgerSnapshot {
    let worker = WorkerSection::from_capture(capture).unwrap();
    let request = worker.receipt.request.clone();
    let day = request.from_hour.date_naive();
    let WindowConsistency::NotApplicable(na) = window else {
        unreachable!()
    };
    let segment = source.body.as_ref().unwrap();
    let mut snapshot = LedgerSnapshot {
        scope_pin: [0; 32],
        request: request.clone(),
        required_cut: segment.to_cut,
        source: source.clone(),
        source_receipt: ledger::Receipt {
            request,
            cut: segment.to_cut,
            digest: Sha256::digest(segment.sha256).into(),
        },
        cp: worker.actuals,
        cp_receipt: worker.receipt,
        active: na.active.clone(),
        window: window.clone(),
        // Synthetic independent archive metadata. No archive pass is implied.
        archive_from: day,
        archive_through: day,
        archive_digests: BTreeMap::from([(day, [11; 32])]),
        sealed_usage: vec![],
        organizations: [id(7)].into_iter().collect(),
        production_environments: worker.production,
        exclusions: vec![],
    };
    snapshot.scope_pin = scope_digest(&snapshot);
    snapshot
}

async fn publish(files: &Files, op: &Operation, cp: &[Part], snapshot: &LedgerSnapshot) -> Receipt {
    let journal = journal_parts(
        &snapshot.request,
        snapshot.required_cut,
        snapshot.source.clone(),
        &snapshot.window,
    )
    .unwrap();
    let mut bytes = Vec::new();
    for parts in [cp.to_vec(), journal.collect()] {
        let (sender, mut reader) = UnixStream::pair().unwrap();
        let (sent, read) =
            tokio::join!(send_section(sender, parts), reader.read_to_end(&mut bytes));
        sent.unwrap();
        read.unwrap();
    }
    files.save(
        op,
        ArtifactKind::SeedVerification,
        op.source.frozen_cut,
        &bytes,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn exercise(
    files: &Files,
    op: &Operation,
    exposure: ReceiptRef,
    status_pin: Uuid,
    source: &HeldSource,
    window: &WindowConsistency,
    captures: (restore_capture::Capture, restore_capture::Capture),
    admin: &PgPool,
    endpoint: Endpoint<'_>,
) {
    let mut expected = first_observation(captures.0, source, window);
    let day = crate::archived_day();
    expected.archive_from = day.day;
    expected.archive_through = day.day;
    expected.archive_digests = BTreeMap::from([(day.day, day.sha256)]);
    expected.scope_pin = scope_digest(&expected);
    if env::var("METRILARK_TEST_HOURS_HOST").as_deref() == Ok("isolated-linux") {
        Box::pin(host::exercise(
            files, admin, op, exposure, status_pin, &expected,
        ))
        .await;
        return;
    }
    let worker: Vec<_> = worker_parts(captures.1).unwrap().collect();
    let receipt = publish(files, op, &worker, &expected).await;
    Box::pin(audit::exercise(
        admin, op, exposure, status_pin, &receipt, &expected, endpoint,
    ))
    .await;
    let open = |state: Inventory| {
        LiveReplay {
            operation: op,
            exposure,
            status_pin,
            receipt: &receipt,
        }
        .check_files(&files.store(), state)
    };
    assert!(read_pinned(&files.store(), &receipt, inventory(&expected)).is_err());
    open(inventory(&expected)).unwrap();
    open(inventory(&expected)).unwrap();
    for n in 0..5 {
        let mut changed = inventory(&expected);
        match n {
            0 => changed.scope_pin[0] ^= 1,
            1 => changed.required_cut.as_mut().unwrap().seq -= 1,
            2 => changed.organizations.clear(),
            3 => changed.archive_digests.clear(),
            _ => changed.request.from_hour -= Duration::hours(1),
        }
        assert!(open(changed).is_err());
    }
    for name in [
        "seed_source.body",
        "seed_overlap.body",
        "window.body",
        "seed_verification.receipt",
        "seed_verification.body",
    ] {
        let path = files.slot.join(name);
        let detached = files.slot.join("detached");
        fs::rename(&path, &detached).unwrap();
        assert!(open(inventory(&expected)).is_err(), "{name}");
        let mut copy = fs::read(&detached).unwrap();
        let index = copy.len() / 2;
        copy[index] ^= 1;
        let mut replacement = fs::OpenOptions::new()
            .mode(0o600)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        replacement.write_all(&copy).unwrap();
        drop(replacement);
        assert!(open(inventory(&expected)).is_err(), "{name}");
        fs::remove_file(&path).unwrap();
        fs::rename(detached, path).unwrap();
        open(inventory(&expected)).unwrap();
    }
    // Even a second internally consistent pair and matching manifest
    // cannot substitute a different journal for the held original.
    for suffix in ["reserve", "receipt", "body"] {
        let name = format!("seed_verification.{suffix}");
        fs::rename(
            files.slot.join(&name),
            files.slot.join(format!("{name}.saved")),
        )
        .unwrap();
    }
    let body = expected.source.body.as_mut().unwrap();
    body.rows[0].billable += 1;
    body.sha256 = segment_digest(&expected.request, body);
    expected.source_receipt.digest = Sha256::digest(body.sha256).into();
    expected.scope_pin = scope_digest(&expected);
    let replacement = publish(files, op, &worker, &expected).await;
    let replay = LiveReplay {
        operation: op,
        exposure,
        status_pin,
        receipt: &replacement,
    };
    assert_eq!(
        replay.check_files(&files.store(), inventory(&expected)),
        Err(seed::Closed::Conflict)
    );
}

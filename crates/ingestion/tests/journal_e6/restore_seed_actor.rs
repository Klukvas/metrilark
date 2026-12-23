//! 4-07 S15 on the real one-shot actor: R5 seed boundary/overlap with the
//! actor's own refusals, and `PROOF-FULL-SEED-SUPPORT` (caps, free space,
//! refusal before any seed DML and so before the reserve).
use crate::fixture::{organization, project};
use crate::quota_runtime::state;
use crate::seed_fixture::{ActorRoot, Fixture, setup};
use chrono::Duration as Span;
use metrilark_ingestion::budget_sampler::seed::sink_actor::ActorSink;
use metrilark_ingestion::budget_sampler::seed::{
    ArtifactKind, Binding, Closed, Cursor, Envelope, MAX_FILE_BYTES, Position, ReadRequest,
    Receipt, Record, RecordsStream, SeedSink, SeedStream,
};
use std::collections::BTreeMap;

/// Every record of a published slot, read back page by page by the actor.
async fn records(sink: &mut ActorSink, binding: &Binding) -> Vec<Record> {
    let (mut all, mut offset) = (Vec::new(), 0);
    loop {
        let page = sink
            .readback(&ReadRequest::Slot(binding.clone()), offset)
            .await
            .expect("readback")
            .expect("published slot");
        offset = page.next_offset;
        all.extend(page.records);
        if page.complete {
            return all;
        }
    }
}

/// The retained h₀ row of the overlap and the correction it implies per organization.
async fn swap(retained: uuid::Uuid) -> BTreeMap<uuid::Uuid, i64> {
    let mut fixture = setup(None, 0).await;
    for org in [organization(1), organization(2)] {
        sqlx::query("INSERT INTO journal.quota_usage (organization_id,project_id,env_kind,source_class,bill_class,hour_utc,count) VALUES ($1,$2,1,1,1,$3,1)")
            .bind(org).bind(project(1)).bind(fixture.operation.scope.from_hour).execute(&fixture.admin).await.expect("dimensioned source");
    }
    fixture.event(80, 80, retained).await;
    fixture.operation.source.frozen_cut.position = Some(Position { txid: 80, seq: 80 });
    crate::fixture::exec_ok(
        &fixture.admin,
        "UPDATE journal.sampler_cursor SET txid='80'::xid8,seq=80",
    )
    .await;
    let mut producer = fixture.actor_producer().await;
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("exact hourly coverage");
    drop(producer);
    let mut reader = fixture.store.sink(&fixture.operation).await;
    let rows: Vec<_> = records(
        &mut reader,
        &fixture.operation.binding(ArtifactKind::SeedOverlap),
    )
    .await
    .into_iter()
    .filter_map(|record| match record {
        Record::Retained { row } => Some(row),
        _ => None,
    })
    .collect();
    reader.finish().await.expect("actor exits cleanly");
    let [row] = rows.as_slice() else {
        panic!("one retained h₀ row: {rows:?}");
    };
    assert_eq!(
        (row.position.txid, row.quota.key.hour),
        (80, fixture.operation.scope.from_hour)
    );
    [organization(1), organization(2)]
        .into_iter()
        .map(|org| (org, 1 - i64::from(row.quota.key.organization_id == org)))
        .collect()
}

struct Failing;

impl SeedStream for Failing {
    async fn next(&mut self) -> Result<Option<Record>, Closed> {
        Err(Closed::Database)
    }
    fn cursor(&self) -> Result<Cursor, Closed> {
        Err(Closed::Database)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn restore_seed_overlap_vectors() {
    ActorRoot::announce_same_uid();
    let a = swap(organization(1)).await;
    let b = swap(organization(2)).await;
    assert_eq!((a[&organization(1)], a[&organization(2)]), (0, 1));
    assert_eq!((b[&organization(1)], b[&organization(2)]), (1, 0));
    // Partial overlap slot (an interrupted put) closes the hold, no DML.
    let fixture = setup(None, 0).await;
    let mut sink = fixture.store.sink(&fixture.operation).await;
    let overlap = fixture.operation.binding(ArtifactKind::SeedOverlap);
    assert_eq!(
        sink.put(&overlap, &mut Failing).await,
        Err(Closed::Database)
    );
    sink.finish().await.expect("actor exits");
    let before = state(&fixture.admin).await;
    let mut producer = fixture.actor_producer().await;
    assert_eq!(
        producer.hold_old_source(&fixture.operation).await.err(),
        Some(Closed::Partial)
    );
    assert_eq!(state(&fixture.admin).await, before);
    drop(producer);
    // Unknown source hour: outside retained history, no hourly body.
    let mut expired = setup(None, 0).await;
    expired.operation.scope.from_hour -= Span::days(90);
    expired.operation.scope.to_hour = expired.operation.scope.from_hour + Span::hours(2);
    let before = state(&expired.admin).await;
    let mut producer = expired.actor_producer().await;
    assert_eq!(
        producer.hold_old_source(&expired.operation).await.err(),
        Some(Closed::Coverage)
    );
    assert_eq!(state(&expired.admin).await, before);
    drop(producer);
    foreign_writes_are_refused(&setup(None, 0).await).await;
}

/// Another operation, dataset or activation, or other content in a
/// published slot: refused by the actor. No path or name crosses at all.
async fn foreign_writes_are_refused(fixture: &Fixture) {
    let mut sink = fixture.store.sink(&fixture.operation).await;
    let cut = fixture.operation.source.cp_cursor;
    let stream = |count: usize| RecordsStream {
        records: (0..count).map(|_| Record::Cut { cursor: cut }).collect(),
        cut,
    };
    let paired = fixture.operation.binding(ArtifactKind::SeedVerification);
    assert_eq!(
        sink.put(&paired, &mut stream(3)).await,
        Err(Closed::Provenance)
    );
    let gap = fixture.operation.binding(ArtifactKind::SeedGapActuals);
    assert_eq!(
        sink.put(&gap, &mut stream(1)).await,
        Err(Closed::Provenance)
    );
    assert_eq!(
        sink.readback(&ReadRequest::Slot(gap.clone()), 0).await,
        Err(Closed::Provenance)
    );
    let mut fake = receipt_of(&fixture.operation);
    fake.envelope.binding = gap;
    assert_eq!(
        sink.readback(&ReadRequest::Receipt(fake), 0).await,
        Err(Closed::Provenance)
    );
    let mine = fixture.operation.binding(ArtifactKind::SeedInput);
    let receipt = sink.put(&mine, &mut stream(3)).await.expect("own slot");
    assert_eq!(sink.put(&mine, &mut stream(3)).await, Ok(receipt.clone()));
    assert_eq!(sink.put(&mine, &mut stream(4)).await, Err(Closed::Conflict));
    let mut other_operation = mine.clone();
    other_operation.operation_id = uuid::Uuid::new_v4();
    let mut other_dataset = mine.clone();
    other_dataset.target.dataset_id = uuid::Uuid::new_v4();
    let mut other_activation = mine.clone();
    other_activation.target.activation_id = uuid::Uuid::new_v4();
    for binding in [other_operation, other_dataset, other_activation] {
        assert_eq!(
            sink.put(&binding, &mut stream(1)).await,
            Err(Closed::Provenance)
        );
    }
    sink.finish().await.expect("actor exits");
    let program = env!("CARGO_BIN_EXE_metrilark-seed-sink");
    let operation = fixture.operation.operation_id.to_string();
    let dataset = fixture.operation.target.dataset_id.to_string();
    let activation = fixture.operation.target.activation_id.to_string();
    for argv in [
        vec![operation.as_str(), dataset.as_str(), activation.as_str()],
        vec![
            operation.as_str(),
            dataset.as_str(),
            activation.as_str(),
            "1",
            "/tmp/x",
        ],
        vec![operation.as_str(), dataset.as_str(), "../x", "1"],
    ] {
        let status = std::process::Command::new(program)
            .args(&argv)
            .env_clear()
            .stdin(std::process::Stdio::null())
            .status()
            .expect("actor runs");
        assert_eq!(status.code(), Some(2), "usage refusal for {argv:?}");
    }
}

/// A receipt-shaped value to fill a large record; the sink checks bytes, not meaning.
fn receipt_of(operation: &metrilark_ingestion::budget_sampler::seed::Operation) -> Receipt {
    Receipt {
        receipt_id: uuid::Uuid::new_v4(),
        envelope: Envelope {
            binding: operation.binding(ArtifactKind::SeedSource),
            cursor: operation.source.cp_cursor,
            row_count: 0,
            byte_count: 0,
            sha256: [0; 32],
        },
    }
}

/// About `left` bytes of copies of one large record, as a proof body would stream.
struct Proof {
    left: u64,
    template: Record,
    cut: Cursor,
    emitted: u64,
}

impl SeedStream for Proof {
    async fn next(&mut self) -> Result<Option<Record>, Closed> {
        if self.left == 0 {
            return Ok(None);
        }
        let record = self.template.clone();
        let size = metrilark_ingestion::budget_sampler::seed::encode(&record)?.len() as u64;
        self.left = self.left.saturating_sub(size);
        self.emitted += size;
        Ok(Some(record))
    }
    fn cursor(&self) -> Result<Cursor, Closed> {
        Ok(self.cut)
    }
}

const FULL_PROOF_BYTES: u64 = 724_275_461;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn restore_full_seed_cap_vectors() {
    ActorRoot::announce_same_uid();
    let fixture = setup(None, 0).await;
    let operation = &fixture.operation;
    let cut = operation.source.cp_cursor;
    let template = Record::Overlap {
        operation: operation.clone(),
        source: receipt_of(operation),
        snapshot: "9".repeat(1024 * 1024),
    };
    // Below the cap: 64 MiB captured, fsynced and read back whole.
    let mut sink = fixture.store.sink(operation).await;
    let below = operation.binding(ArtifactKind::SeedOverlap);
    let mut proof = Proof {
        left: 64 * 1024 * 1024,
        template: template.clone(),
        cut,
        emitted: 0,
    };
    let receipt = sink.put(&below, &mut proof).await.expect("below the cap");
    assert_eq!(receipt.envelope.byte_count, proof.emitted);
    let read = records(&mut sink, &below).await;
    assert_eq!(read.len() as u64, receipt.envelope.row_count);
    // The full proof: refused at the 256 MiB file cap, never truncated; the
    // slot stays partial and no body is published.
    let above = operation.binding(ArtifactKind::SeedSource);
    let mut proof = Proof {
        left: FULL_PROOF_BYTES,
        template,
        cut,
        emitted: 0,
    };
    assert_eq!(sink.put(&above, &mut proof).await, Err(Closed::Cap));
    assert!(
        proof.emitted <= MAX_FILE_BYTES + 2 * 1024 * 1024,
        "refused at the cap, not at the end"
    );
    assert_eq!(
        sink.readback(&ReadRequest::Slot(above.clone()), 0).await,
        Err(Closed::Partial)
    );
    sink.finish().await.expect("actor exits");
    let directory = fixture
        .store
        .root
        .join(operation.target.dataset_id.to_string())
        .join(operation.operation_id.to_string());
    let mut names: Vec<String> = std::fs::read_dir(&directory)
        .expect("operation directory")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "seed_overlap.body",
            "seed_overlap.receipt",
            "seed_overlap.reserve",
            "seed_source.reserve"
        ],
        "no temporary file and no body above the cap"
    );
    // No space beyond the 2 GiB floor: the hold is refused before any seed
    // DML, so the restore stops before it reserves a generation.
    let full = ActorRoot::new(Some(u64::MAX / 4));
    let before = state(&fixture.admin).await;
    let mut producer = fixture.actor_producer_with(&full, operation).await;
    assert_eq!(
        producer.hold_old_source(operation).await.err(),
        Some(Closed::Cap)
    );
    assert_eq!(state(&fixture.admin).await, before);
}

//! An in-process typed actor and CP reader; every journal read/write still
//! runs through the product producer on its actual budget_sampler LOGIN.
//! 4-07 S15 adds the real one-shot actor (`metrilark-seed-sink`) on a
//! private store per fixture.
use crate::fixture::{await_cycle, hour_start, organization, project, reset};
use crate::sampler::{Sampler, options};
use chrono::Duration as Span;
use metrilark_ingestion::budget_sampler::seed::sink_actor::{ActorSink, Launcher};
use metrilark_ingestion::budget_sampler::seed::*;
use sqlx::{PgPool, Row as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;
use uuid::Uuid;

pub struct Fixture {
    pub admin: PgPool,
    pub operation: Operation,
    pub ledger: FinalLedgerReceipt,
    pub cp: CountingControlPlane,
    pub actor: MemorySeedSink,
    pub store: ActorRoot,
}

/// A private seed store and its actor config. Here the actor runs under
/// the producer's UID (CI, macOS); its separate fixed UID is a stand check.
pub struct ActorRoot {
    directory: PathBuf,
    config: PathBuf,
    pub root: PathBuf,
}

impl ActorRoot {
    pub fn new(min_free_bytes: Option<u64>) -> Self {
        let directory = std::env::temp_dir().join(format!("e6-seed-actor-{}", Uuid::new_v4()));
        let root = directory.join("store");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&root)
            .expect("store root");
        let config = directory.join("seed-sink.conf");
        let mut text = format!(
            "root={}\nproducer_uid={}\n",
            root.display(),
            rustix::process::geteuid().as_raw()
        );
        if let Some(bytes) = min_free_bytes {
            text.push_str(&format!("min_free_bytes={bytes}\n"));
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&config)
            .expect("actor config");
        std::io::Write::write_all(&mut file, text.as_bytes()).expect("actor config text");
        Self {
            directory,
            config,
            root,
        }
    }
    /// The explicit marker of every test on the real actor (decision 4-07 S15).
    pub fn announce_same_uid() {
        eprintln!(
            "SEED_ACTOR_SAME_UID: the actor shares the producer UID here; the separate fixed UID is verified only on the stand"
        );
    }
    pub fn launcher(&self) -> Launcher {
        Launcher::Program {
            program: env!("CARGO_BIN_EXE_metrilark-seed-sink").into(),
            config: self.config.clone(),
            same_uid: true,
        }
    }
    pub async fn sink(&self, operation: &Operation) -> ActorSink {
        ActorSink::spawn(&self.launcher(), operation.operation_id, operation.target)
            .await
            .expect("seed actor session")
    }
}

impl Drop for ActorRoot {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.directory) {
            eprintln!("seed actor store cleanup failed: {error:?}");
        }
    }
}

pub async fn setup(position: Option<Position>, count: i64) -> Fixture {
    let admin = reset().await;
    let initial = Sampler::plain("e6-seed-source");
    await_cycle(&admin, Duration::from_secs(10)).await;
    initial.stop().await.expect("initial stop");
    let row = sqlx::query("SELECT dataset_id,activation_id,epoch FROM journal.journal_meta")
        .fetch_one(&admin)
        .await
        .expect("origin");
    let source = Origin {
        dataset_id: row.get(0),
        activation_id: row.get(1),
        epoch: row.get(2),
    };
    let target = Origin {
        activation_id: Uuid::new_v4(),
        epoch: 2,
        ..source
    };
    let hour = hour_start(&admin).await;
    let operation = Operation {
        operation_id: Uuid::new_v4(),
        target,
        scope: Scope {
            organization: OrganizationScope::All,
            from_hour: hour - Span::hours(1),
            to_hour: hour + Span::hours(1),
        },
        source: SourceContext {
            ordinary_certificate_id: Uuid::new_v4(),
            cp_cursor: Cursor {
                origin: source,
                position: None,
            },
            frozen_cut: Cursor {
                origin: source,
                position: None,
            },
            hourly_body: None,
            prior_input_body: None,
        },
    };
    let cursor = Cursor {
        origin: target,
        position,
    };
    let rows = if count == 0 {
        vec![]
    } else {
        vec![LedgerRow {
            environment_id: Uuid::new_v4(),
            window_start: hour - Span::hours(1),
            quota: QuotaRow {
                key: QuotaKey {
                    organization_id: organization(1),
                    project_id: project(1),
                    env_kind: 1,
                    source_class: 1,
                    bill_class: 1,
                    hour: hour - Span::hours(1),
                },
                count,
            },
        }]
    };
    let ledger = FinalLedgerReceipt {
        receipt_id: Uuid::new_v4(),
        operation_id: operation.operation_id,
        target,
        cursor,
        counts_sha256: ledger_digest(&rows).expect("ledger digest"),
    };
    Fixture {
        admin,
        operation,
        ledger,
        cp: CountingControlPlane::new(cursor, rows),
        actor: MemorySeedSink::new(),
        store: ActorRoot::new(None),
    }
}

impl Fixture {
    pub async fn producer(&self) -> SeedProducer<MemorySeedSink, CountingControlPlane> {
        // SQLx closing/dropping a socket does not acknowledge server-side
        // session teardown. Observe release before the single product attempt;
        // do not turn a real NotLeader refusal into a hidden connect retry.
        crate::fixture::eventually(
            "seed producer lock handoff",
            Duration::from_secs(10),
            || async { crate::fixture::leader_pid(&self.admin).await.is_none() },
        )
        .await;
        SeedProducer::connect(&options(), self.cp.clone(), self.actor.clone())
            .await
            .expect("actual sampler session")
    }
    /// The producer on the real one-shot actor of this fixture's store.
    pub async fn actor_producer(&self) -> SeedProducer<ActorSink, CountingControlPlane> {
        self.actor_producer_with(&self.store, &self.operation).await
    }
    pub async fn actor_producer_with(
        &self,
        store: &ActorRoot,
        operation: &Operation,
    ) -> SeedProducer<ActorSink, CountingControlPlane> {
        crate::fixture::eventually(
            "seed producer lock handoff",
            Duration::from_secs(10),
            || async { crate::fixture::leader_pid(&self.admin).await.is_none() },
        )
        .await;
        let sink = store.sink(operation).await;
        SeedProducer::connect(&options(), self.cp.clone(), sink)
            .await
            .expect("actual sampler session")
    }
    pub async fn activate(&self) {
        let target = self.operation.target;
        sqlx::query("UPDATE journal.journal_meta SET activation_id=$1,epoch=$2,generation=$2,phase='active',operation_id=$3")
            .bind(target.activation_id).bind(target.epoch).bind(self.operation.operation_id).execute(&self.admin).await.expect("target activation");
        sqlx::query("UPDATE journal.journal_cursor SET activation_id=$1,epoch=$2,certificate_kind='restore_floor',prefix_receipt_id=$3")
            .bind(target.activation_id).bind(target.epoch).bind(Uuid::new_v4()).execute(&self.admin).await.expect("target J");
    }
    pub async fn event(&self, txid: u64, seq: i64, org: Uuid) {
        sqlx::query("INSERT INTO journal.event (txid,seq,accepted_at,organization_id,project_id,environment_id,env_kind,source_class,bill_class,event_id,generation,analytic_date,tariff_rules_version,schema_version,cleaner_version,payload_format,batch_index,record_bytes,late,clock_skew,has_business_key,payload) OVERRIDING SYSTEM VALUE VALUES ($1::text::xid8,$2,$3,$4,$5,$6,1,1,1,'seed-fixture-event-'||$2::text,1,($3 AT TIME ZONE 'UTC')::date,1,1,1,1,0,121,false,false,false,'x'::bytea)")
            .bind(txid.to_string()).bind(seq).bind(self.operation.scope.from_hour+Span::minutes(10)).bind(org)
            .bind(project(1)).bind(Uuid::new_v4()).execute(&self.admin).await.expect("retained event");
    }
    pub fn cp_fetches(&self) -> usize {
        self.cp.fetches.load(Ordering::SeqCst)
    }
    pub async fn raw_total(&self) -> i64 {
        sqlx::query_scalar("SELECT coalesce(sum(count),0)::bigint FROM journal.quota_usage")
            .fetch_one(&self.admin)
            .await
            .expect("raw total")
    }
}

//! Use the same evidence and ledger source as the copy check. The
//! registered installation is available only in the isolated test drill.
use crate::settings;
use metrilark_core::{config::LedgerArchiveSettings, deploy::DeployEnv};
use metrilark_ops::{
    fencing::node::SshNodes,
    host::recovery::registered_readers,
    restore::cp_failover::{
        Failover,
        ledger_gap::RegisteredArchive,
        verify::{Attempt, Compared},
    },
};
use metrilark_storage::{backup_store::S3Bucket, ledger_archive::S3LedgerArchive};

struct Readers {
    nodes: SshNodes,
    evidence: S3Bucket,
    versions: S3Bucket,
    archive: S3LedgerArchive,
}
impl Readers {
    fn open() -> Result<Self, &'static str> {
        let nodes = registered_readers()?;
        let (evidence, _, env) = settings::load_backup_buckets()?;
        let (source, source_env) = settings::load_bucket(
            "METRILARK__BACKUP_SOURCE_LEDGER",
            "backup_source_configuration_invalid",
        )?;
        if env != Some(DeployEnv::Test) || source_env != env {
            return Err("ledger_readers_unavailable");
        }
        let evidence = S3Bucket::versioned_evidence(&evidence, env)?;
        let versions = S3Bucket::ledger_versions(&source, env)?;
        let archive = S3LedgerArchive::from_config(
            &LedgerArchiveSettings {
                enabled: true,
                endpoint: source.endpoint,
                bucket: source.bucket,
                region: source.region,
                path_style: source.path_style,
                access_key_id: source.access_key_id,
                secret_access_key: source.secret_access_key,
                ..Default::default()
            },
            env,
        )?;
        Ok(Self {
            nodes,
            evidence,
            versions,
            archive,
        })
    }

    fn sources(&self) -> RegisteredArchive<'_, S3Bucket> {
        RegisteredArchive {
            nodes: &self.nodes,
            evidence: &self.evidence,
            versions: &self.versions,
            archive: &self.archive,
        }
    }
}

pub(super) async fn compare(cp: &Failover, attempt: &Attempt) -> Result<Compared, &'static str> {
    let readers = Readers::open()?;
    Box::pin(attempt.measure(cp, &readers.sources()))
        .await
        .map_err(|e| e.0)
}

pub(in crate::restore) async fn pin_archive(
    cp: &Failover,
    operation: uuid::Uuid,
) -> Result<(), &'static str> {
    let readers = Readers::open()?;
    Box::pin(cp.record_registered_archive(operation, &readers.sources()))
        .await
        .map_err(|e| e.0)
}

pub(in crate::restore) async fn collect_hours(
    cp: &Failover,
    operation: uuid::Uuid,
) -> Result<(), &'static str> {
    let readers = Readers::open()?;
    Box::pin(cp.collect_pinned_hours(operation, &readers.sources()))
        .await
        .map_err(|e| e.0)
}

/// Reopen an existing completion pair without a journal or restore login.
pub(in crate::restore) async fn check_hours(
    cp: &Failover,
    operation: uuid::Uuid,
) -> Result<serde_json::Value, &'static str> {
    let readers = Readers::open()?;
    Box::pin(cp.recheck_registered_hours(
        operation,
        &readers.nodes,
        &readers.evidence,
        &readers.versions,
        &readers.archive,
    ))
    .await
    .map_err(|error| error.0)
}

pub(in crate::restore) enum SourceStep {
    Inspect,
    Before,
    Load,
    Capture,
    Apply,
}

pub(in crate::restore) async fn source_step(
    step: SourceStep,
    cp: &Failover,
    operation: uuid::Uuid,
) -> Result<(), &'static str> {
    let readers = Readers::open()?;
    let settings = settings::load_journal_failover()?;
    let journal = metrilark_storage::postgres::lazy_pool(&settings, "journal_failover_db")
        .map_err(|_| "journal_failover_credentials_invalid")?;
    let checked = match step {
        SourceStep::Inspect => {
            Box::pin(cp.check_registered_source(operation, &journal, &readers.sources())).await
        }
        SourceStep::Before => {
            Box::pin(cp.record_registered_before(operation, &journal, &readers.sources())).await
        }
        SourceStep::Capture => {
            Box::pin(cp.capture_registered_archive(operation, &journal, &readers.sources())).await
        }
        SourceStep::Load | SourceStep::Apply => {
            let settings = crate::settings::load_restore()?;
            let pool = metrilark_storage::postgres::lazy_pool(&settings, "restore_db")
                .map_err(|_| "restore_credentials_invalid")?;
            let sources = readers.sources();
            let result = if matches!(step, SourceStep::Apply) {
                Box::pin(cp.apply_registered_archive(operation, &journal, &sources, &pool)).await
            } else {
                Box::pin(cp.load_registered_archive(operation, &journal, &sources, &pool)).await
            };
            pool.close().await;
            result
        }
    };
    journal.close().await;
    checked.map_err(|e| e.0)
}

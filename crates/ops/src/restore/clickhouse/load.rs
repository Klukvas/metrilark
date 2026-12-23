//! Step 2: load the copy under `metrilark` from the operator host (4-07 S1).
//!
//! The byte work — download, size and sha256 against `.done.json`, `age -d`,
//! schema migrations to the copy's version N, fingerprint compare before any
//! attach, `clickhouse-backup restore --data` without
//! `_metrilark_ch_migrations` and `build_tmp.*`, migrations to head — is
//! `scripts/backup/ch_restore_load.sh`. This side reads the `.done.json`
//! details every later step needs and refuses a copy newer than the binary
//! before the loader starts. DDL from the copy is never run.
use super::ChRestoreError;
use crate::backup::manifest::{Store, check_details};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The ClickHouse fields of a copy's `.done.json` (`details`, 4-07 S8).
#[derive(Debug, Clone, PartialEq)]
pub struct CopyDetails {
    pub freeze_at: DateTime<Utc>,
    pub migration_version: u64,
    pub schema_fingerprint: String,
    /// The newest `ingest_checkpoint` row at FREEZE; `None` for an empty copy.
    pub ingest_checkpoint: Option<Value>,
}

impl CopyDetails {
    /// `details` of a `.done.json` (the whole manifest object).
    pub fn from_done(done: &Value) -> Result<Self, ChRestoreError> {
        let details = done
            .get("details")
            .ok_or(ChRestoreError::Manifest("details missing"))?;
        if !check_details(Store::Ch, details) {
            return Err(ChRestoreError::Manifest(
                "details are not a ClickHouse copy",
            ));
        }
        let text = |key: &str| details.get(key).and_then(Value::as_str);
        let freeze_at = text("freeze_at")
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
            .ok_or(ChRestoreError::Manifest("freeze_at"))?
            .with_timezone(&Utc);
        let migration_version = details
            .get("clickhouse_migration_version")
            .and_then(Value::as_u64)
            .ok_or(ChRestoreError::Manifest("clickhouse_migration_version"))?;
        let schema_fingerprint = text("schema_fingerprint")
            .ok_or(ChRestoreError::Manifest("schema_fingerprint"))?
            .to_owned();
        let ingest_checkpoint = details
            .get("ingest_checkpoint")
            .filter(|row| !row.is_null())
            .cloned();
        Ok(Self {
            freeze_at,
            migration_version,
            schema_fingerprint,
            ingest_checkpoint,
        })
    }

    /// Bind the two phases to the exact first manifest and checkpoint.
    /// The report contains no object locations or raw checkpoint body.
    pub fn audit_identity(&self, manifest: &[u8]) -> Value {
        use crate::backup::manifest::sha256_hex;
        use sha2::{Digest, Sha256};
        let checkpoint = self.ingest_checkpoint.as_ref();
        serde_json::json!({
            "freeze_at": self.freeze_at.to_rfc3339(),
            "clickhouse_migration_version": self.migration_version,
            "schema_fingerprint": self.schema_fingerprint,
            "journal_epoch":checkpoint.and_then(|row|row.get("journal_epoch")),
            "manifest_sha256":sha256_hex(&Sha256::digest(manifest).into()),
            "checkpoint_sha256":checkpoint.map(|row|sha256_hex(&Sha256::digest(row.to_string().as_bytes()).into())),
        })
    }

    /// A copy newer than this binary's migrations: STOP (§10 step 2).
    pub fn check_version(&self, binary_head: u64) -> Result<(), ChRestoreError> {
        if self.migration_version > binary_head {
            return Err(ChRestoreError::CopyNewerThanBinary {
                copy: self.migration_version,
                binary: binary_head,
            });
        }
        Ok(())
    }
}

/// Arguments of `ch_restore_load.sh`; the target is a clean ClickHouse.
#[derive(Debug, Clone)]
pub struct LoadTarget {
    pub script: PathBuf,
    pub backup_id: String,
    pub container: String,
    pub port: u16,
    pub network: String,
    pub image: String,
    pub metrilark_bin: PathBuf,
    pub secrets: PathBuf,
}

impl LoadTarget {
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.script);
        command
            .arg("--backup-id")
            .arg(&self.backup_id)
            .arg("--target")
            .arg(&self.container)
            .arg("--target-port")
            .arg(self.port.to_string())
            .arg("--network")
            .arg(&self.network)
            .arg("--image")
            .arg(&self.image)
            .arg("--bin")
            .arg(&self.metrilark_bin)
            .arg("--secrets")
            .arg(&self.secrets);
        command
    }
}

/// Checks the copy against the binary, then runs the loader to completion.
pub fn load_copy(
    details: &CopyDetails,
    target: &LoadTarget,
    binary_head: u64,
) -> Result<(), ChRestoreError> {
    details.check_version(binary_head)?;
    let status = target
        .command()
        .status()
        .map_err(|_| ChRestoreError::Loader(None))?;
    if status.success() {
        Ok(())
    } else {
        Err(ChRestoreError::Loader(status.code()))
    }
}

/// The loader shipped next to the binary's repository checkout.
pub fn default_script(repository: &Path) -> PathBuf {
    repository.join("scripts/backup/ch_restore_load.sh")
}

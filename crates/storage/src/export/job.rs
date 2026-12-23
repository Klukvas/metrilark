//! Control-plane SQL of the export job (4-06 S11): two service-wide slots, the
//! fair queue (D-9) and the job's transitions. Every API instance runs the
//! job; a slot is a session advisory lock, so the service as a whole never
//! builds more than [`SLOT_LOCKS`] exports at once.
//!
//! The job acts for the member who queued it, without a session: before
//! `running` and again before `ready` it repeats that member's admission under
//! `createExport`'s rule and the project's state, as the request did. The key
//! of a file reaches the row only with `ready`; a row that left `running`
//! meanwhile (property or account deletion, a purge, the janitor) is never
//! published.
use super::steps::ExportSlot;
use crate::projects::ProjectError;
use chrono::{DateTime, Utc};
use metrilark_control::authz::Rule;
use metrilark_core::config::PostgresSettings;
use sqlx::Connection;
use std::collections::BTreeSet;
use std::future::Future;
use uuid::Uuid;
use zeroize::Zeroizing;

/// One session lock per slot; the queue's own lock serializes the claims.
pub const SLOT_LOCKS: [i64; 2] = [-0x2350_0000_0000_0005, -0x2350_0000_0000_0006];

/// Why a job ends in `failed` (the closed `export.error_code` list).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailCode {
    /// The requester's account is no longer active or is held.
    AccountDeleted,
    /// The requester lost the organization or the project left `active`.
    EntityDeleted,
    /// The decrypted zip is over 1 GiB (D-5).
    TooLarge,
    InternalError,
}

impl FailCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AccountDeleted => "account_deleted",
            Self::EntityDeleted => "entity_deleted",
            Self::TooLarge => "too_large",
            Self::InternalError => "internal_error",
        }
    }
}

/// A job this slot moved to `running`.
#[derive(Debug, Clone, PartialEq)]
pub struct RunningExport {
    pub id: Uuid,
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub requested_by: Uuid,
    pub generation: i64,
    pub request: serde_json::Value,
    pub created_at: DateTime<Utc>,
}

impl RunningExport {
    /// Report reads for this job: its requester, organization and project only.
    pub fn reader(&self) -> crate::projects::ExportReader {
        crate::projects::ExportReader::new(self.requested_by, self.organization_id, self.project_id)
    }
}

/// What a claim found.
#[derive(Debug, Clone, PartialEq)]
pub enum Claim {
    /// Nothing queued (in the scope).
    Idle,
    Running(RunningExport),
    /// The next job's requester or project no longer admits it: `failed`.
    Refused {
        id: Uuid,
        code: FailCode,
    },
}

/// Whether a running job may still be published.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    Running,
    /// The row left `running` without this job.
    Gone,
    /// The admission failed: the row is now `failed` with this code.
    Refused(FailCode),
}

/// The outcome of [`ExportSlot::publish`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Published {
    Ready {
        finished_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    },
    Gone,
    Refused(FailCode),
}

/// The sizes and key that `ready` writes. No `Debug` or `Clone`: the key
/// bytes reach the row and nothing else, and are zeroized on drop.
#[allow(
    missing_debug_implementations,
    reason = "a key must not be formattable (4-06: the key never reaches logs)"
)]
pub struct ReadyFile {
    /// `ExportKey::to_stored` bytes.
    pub identity: Zeroizing<Vec<u8>>,
    pub plaintext_size: u64,
    pub size_bytes: u64,
}

#[derive(Clone)]
pub struct PgExportJobs {
    pool: sqlx::PgPool,
}

impl std::fmt::Debug for PgExportJobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgExportJobs").finish_non_exhaustive()
    }
}

/// The file work of a job between its transitions; the API composes,
/// encrypts and stores the file, this module decides when.
pub trait ExportWork: Sync {
    type File: Send + Sync;
    /// Composes and encrypts the file. `TooLarge` or `InternalError` fail the job.
    fn build(
        &self,
        job: &RunningExport,
    ) -> impl Future<Output = Result<Self::File, FailCode>> + Send;
    /// PUTs the file under the job's object key.
    fn upload(
        &self,
        job: &RunningExport,
        file: &Self::File,
    ) -> impl Future<Output = Result<(), FailCode>> + Send;
    /// What `ready` stores for the uploaded file.
    fn ready(&self, file: &Self::File) -> ReadyFile;
    /// Deletes the job's object; true once it is gone (a missing one is gone).
    fn discard(&self, job: &RunningExport) -> impl Future<Output = bool> + Send;
}

/// What one pass of a slot did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotRun {
    /// Another job holds the slot.
    Busy,
    /// Nothing queued.
    Idle,
    Ready {
        id: Uuid,
        finished_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    },
    /// The job failed with `code` here; `object_deleted` once nothing of it is
    /// left in the bucket (otherwise the janitor removes it).
    Failed {
        id: Uuid,
        code: FailCode,
        object_deleted: bool,
    },
    /// The row left `running` without this job (property or account deletion,
    /// a purge, the janitor): nothing was published.
    Gone { id: Uuid, object_deleted: bool },
}

impl PgExportJobs {
    pub fn new(settings: &PostgresSettings) -> Result<Self, ProjectError> {
        if settings.user != "cp_api" {
            return Err(ProjectError::Unavailable);
        }
        let mut dedicated = settings.clone();
        // A connection per slot and one for the orphan sweep.
        dedicated.max_connections = SLOT_LOCKS.len() as u32 + 1;
        Ok(Self {
            pool: crate::postgres::lazy_pool(&dedicated, "control_db")
                .map_err(|_| ProjectError::Unavailable)?,
        })
    }

    /// One job on slot `index` of [`SLOT_LOCKS`], if the slot is free and a
    /// job waits. `scope` limits the queue to some organizations (live tests
    /// share their database with other suites); production passes `None`.
    pub async fn run_slot<W: ExportWork>(
        &self,
        index: usize,
        rule: &Rule,
        scope: Option<&BTreeSet<Uuid>>,
        work: &W,
    ) -> Result<SlotRun, ProjectError> {
        let lock = *SLOT_LOCKS.get(index).ok_or(ProjectError::Unavailable)?;
        // Detached: the session lock leaves with the connection on any return,
        // error or cancellation, never back to a pool.
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(ProjectError::db)?
            .detach();
        if !try_slot(&mut connection, lock).await? {
            return Ok(SlotRun::Busy);
        }
        ExportSlot { connection }.run(rule, scope, work).await
    }

    /// Fails with `internal_error` the `running` jobs no slot runs (an API
    /// stopped or lost its connection mid-job) and deletes their objects,
    /// instead of leaving them to the 24 h timeout. Only when every slot lock
    /// is free: then no instance is building anything, so every `running` row
    /// is an orphan. Returns how many were failed here. `scope` as for
    /// [`Self::run_slot`].
    pub async fn fail_orphans<W: ExportWork>(
        &self,
        scope: Option<&BTreeSet<Uuid>>,
        work: &W,
    ) -> Result<usize, ProjectError> {
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(ProjectError::db)?
            .detach();
        for lock in SLOT_LOCKS {
            if !try_slot(&mut connection, lock).await? {
                return Ok(0);
            }
        }
        let mut sweep = ExportSlot { connection };
        let mut failed = 0;
        let in_scope =
            |job: &RunningExport| scope.is_none_or(|orgs| orgs.contains(&job.organization_id));
        for job in sweep.orphans().await?.into_iter().filter(in_scope) {
            if sweep.fail(job.id, FailCode::InternalError).await? {
                failed += 1;
                sweep.discard(&job, work).await?;
            }
        }
        Ok(failed)
    }
}

/// Takes the session lock of a slot on `connection`; false when another
/// session holds it.
async fn try_slot<C: Connection<Database = sqlx::Postgres>>(
    connection: &mut C,
    lock: i64,
) -> Result<bool, ProjectError> {
    let mut tx = connection.begin().await.map_err(ProjectError::db)?;
    let acquired = sqlx::query!(
        "/*cp:export_job_slot*/ SELECT pg_try_advisory_lock($1) AS acquired",
        lock
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(ProjectError::db)?
    .acquired
    .unwrap_or(false);
    tx.commit().await.map_err(ProjectError::db)?;
    Ok(acquired)
}

impl<C: Connection<Database = sqlx::Postgres>> ExportSlot<C> {
    async fn run<W: ExportWork>(
        mut self,
        rule: &Rule,
        scope: Option<&BTreeSet<Uuid>>,
        work: &W,
    ) -> Result<SlotRun, ProjectError> {
        let job = match self.claim(rule, scope).await? {
            Claim::Idle => return Ok(SlotRun::Idle),
            Claim::Refused { id, code } => {
                return Ok(SlotRun::Failed {
                    id,
                    code,
                    object_deleted: true,
                });
            }
            Claim::Running(job) => job,
        };
        let file = match work.build(&job).await {
            Ok(file) => file,
            Err(code) => return self.abandon(&job, Some(code), work).await,
        };
        match self.check(rule, &job).await? {
            Liveness::Running => {}
            Liveness::Gone => return self.abandon(&job, None, work).await,
            Liveness::Refused(code) => return self.abandon_failed(&job, code, work).await,
        }
        if let Err(code) = work.upload(&job, &file).await {
            return self.abandon(&job, Some(code), work).await;
        }
        match self.publish(rule, &job, work.ready(&file)).await? {
            Published::Ready {
                finished_at,
                expires_at,
            } => Ok(SlotRun::Ready {
                id: job.id,
                finished_at,
                expires_at,
            }),
            Published::Gone => self.abandon(&job, None, work).await,
            Published::Refused(code) => self.abandon_failed(&job, code, work).await,
        }
    }

    /// Fails the row with `code` (none when it already left `running`), then
    /// deletes whatever of the object may have landed: a failed PUT can still
    /// have stored it.
    async fn abandon<W: ExportWork>(
        &mut self,
        job: &RunningExport,
        code: Option<FailCode>,
        work: &W,
    ) -> Result<SlotRun, ProjectError> {
        let failed = match code {
            Some(code) => self.fail(job.id, code).await?,
            None => false,
        };
        let object_deleted = self.discard(job, work).await?;
        Ok(match code {
            Some(code) if failed => SlotRun::Failed {
                id: job.id,
                code,
                object_deleted,
            },
            _ => SlotRun::Gone {
                id: job.id,
                object_deleted,
            },
        })
    }

    /// The row is already `failed` with `code` (a refused admission).
    async fn abandon_failed<W: ExportWork>(
        &mut self,
        job: &RunningExport,
        code: FailCode,
        work: &W,
    ) -> Result<SlotRun, ProjectError> {
        let object_deleted = self.discard(job, work).await?;
        Ok(SlotRun::Failed {
            id: job.id,
            code,
            object_deleted,
        })
    }

    async fn discard<W: ExportWork>(
        &mut self,
        job: &RunningExport,
        work: &W,
    ) -> Result<bool, ProjectError> {
        let deleted = work.discard(job).await;
        if deleted {
            self.object_deleted(job.id).await?;
        }
        Ok(deleted)
    }
}

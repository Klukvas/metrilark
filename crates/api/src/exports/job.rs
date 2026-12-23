//! The export job in the API process (4-06 S11): two slots for the whole
//! service run queued exports. Storage owns the transitions and the fair
//! queue; this module builds each file: the report answers, the CSV archive
//! (S10), age encryption (S8) into a scratch file, the PUT. The answers come
//! through [`ReportSource`], which reaches ClickHouse only through the
//! report queue.
use metrilark_query::export::{
    ArchiveError, Dataset, ExportJob, ReportAnswers, archive_size, compose, write_archive,
};
use metrilark_query::period::Period;
use metrilark_storage::export::{ExportWork, FailCode, ReadyFile, RunningExport, SlotRun};
use metrilark_storage::export_store::{ExportBody, ExportKey, ExportObjectKey, ExportObjects};
use std::future::Future;
use std::io::Write;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

/// Exports failed as `too_large` (D-5); the alert of 4-08 reads it.
pub const EXPORT_SIZE_CAP_TOTAL: &str = "export_size_cap_total";
/// The rule the job repeats for its requester: the one that queued it.
pub const OPERATION: &str = "createExport";

/// `export.request` as `createExport` stored it (canonical).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportRequest {
    pub environment: String,
    pub period: Period,
    pub timezone: String,
    pub filters: Vec<String>,
    pub datasets: Vec<Dataset>,
}

impl ExportRequest {
    /// `None` for anything `createExport` never stores, a nulled filter of a
    /// deleted property key included.
    pub fn parse(request: &serde_json::Value) -> Option<Self> {
        let text = |field: &str| request[field].as_str().map(str::to_owned);
        let date = |field: &str| {
            request[field]
                .as_str()
                .and_then(|raw| chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok())
        };
        let filters = match request.get("filters") {
            None => Vec::new(),
            Some(list) => list
                .as_array()?
                .iter()
                .map(|filter| filter.as_str().map(str::to_owned))
                .collect::<Option<_>>()?,
        };
        let datasets = request["datasets"]
            .as_array()?
            .iter()
            .map(|name| name.as_str().and_then(Dataset::parse))
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            environment: text("environment")?,
            period: Period {
                from: date("from")?,
                to: date("to")?,
            },
            timezone: text("timezone")?,
            filters,
            datasets,
        })
    }
}

/// Why the answers are missing: a stable cause for the log, and the code
/// the job fails with (the requester's or the project's refusal, as the
/// checks around the build give it; otherwise `internal_error`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceError {
    pub cause: &'static str,
    pub code: FailCode,
}

impl SourceError {
    pub fn internal(cause: &'static str) -> Self {
        Self {
            cause,
            code: FailCode::InternalError,
        }
    }
}

pub type SourceFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ReportAnswers, SourceError>> + Send + 'a>>;

/// The report answers of one job, as the HTTP report operations give them.
pub trait ReportSource: Send + Sync {
    fn answers<'a>(
        &'a self,
        job: &'a RunningExport,
        request: &'a ExportRequest,
    ) -> SourceFuture<'a>;
}

/// Builds and stores export files.
pub struct FileWork {
    source: Arc<dyn ReportSource>,
    objects: Arc<dyn ExportObjects>,
    scratch: PathBuf,
    /// The archive cap: [`metrilark_query::export::MAX_ARCHIVE_BYTES`] except
    /// in tests, which cannot write a gibibyte.
    size_cap: u64,
}

impl std::fmt::Debug for FileWork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileWork").finish_non_exhaustive()
    }
}

impl FileWork {
    pub fn new(source: Arc<dyn ReportSource>, objects: Arc<dyn ExportObjects>) -> Self {
        Self {
            source,
            objects,
            scratch: std::env::temp_dir(),
            size_cap: metrilark_query::export::MAX_ARCHIVE_BYTES,
        }
    }

    // Its only caller is job_tests, which exists only with `test-hooks`.
    #[cfg(all(test, feature = "test-hooks"))]
    pub fn with_size_cap(self, size_cap: u64) -> Self {
        Self { size_cap, ..self }
    }
}

/// An encrypted file on local disk, removed when dropped.
#[derive(Debug)]
struct ScratchFile(PathBuf);

impl Drop for ScratchFile {
    fn drop(&mut self) {
        match std::fs::remove_file(&self.0) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                tracing::warn!(target: "metrilark_api::exports", code = "export_scratch_left", "export scratch file was not removed")
            }
        }
    }
}

/// A built export: the key stays in memory until `ready` writes it.
#[allow(
    missing_debug_implementations,
    reason = "a key must not be formattable (4-06: the key never reaches logs)"
)]
pub struct BuiltFile {
    key: ExportKey,
    path: ScratchFile,
    plaintext_size: u64,
    size_bytes: u64,
}

/// A local failure of the build: always `internal_error`.
fn internal<E>(cause: &'static str) -> impl Fn(E) -> (&'static str, FailCode) {
    move |_| (cause, FailCode::InternalError)
}

/// Writes the archive of `files` encrypted to `key` into a new file at
/// `target`; returns the encrypted size.
fn encrypt_archive(
    key: &ExportKey,
    files: &[metrilark_query::export::CsvFile],
    modified: chrono::NaiveDateTime,
    target: &std::path::Path,
) -> Result<u64, (&'static str, FailCode)> {
    let file = std::fs::File::create_new(target).map_err(internal("export_scratch_create"))?;
    let mut writer = key
        .encrypt_into(std::io::BufWriter::new(file))
        .map_err(internal("export_encrypt_failed"))?;
    write_archive(files, modified, &mut writer).map_err(|error| match error {
        ArchiveError::TooLarge { .. } => ("export_archive_too_large", FailCode::TooLarge),
        ArchiveError::Name(_) | ArchiveError::Write(_) => {
            ("export_archive_write", FailCode::InternalError)
        }
    })?;
    let mut out = writer.finish().map_err(internal("export_encrypt_failed"))?;
    out.flush().map_err(internal("export_scratch_write"))?;
    drop(out);
    Ok(std::fs::metadata(target)
        .map_err(internal("export_scratch_write"))?
        .len())
}

fn object_key(job: &RunningExport) -> ExportObjectKey {
    ExportObjectKey::new(job.organization_id, job.project_id, job.id)
}

fn failed(cause: &'static str, code: FailCode) -> FailCode {
    tracing::warn!(target: "metrilark_api::exports", code = code.as_str(), error = cause, "export job failed");
    code
}

impl ExportWork for FileWork {
    type File = BuiltFile;

    async fn build(&self, job: &RunningExport) -> Result<BuiltFile, FailCode> {
        let request = ExportRequest::parse(&job.request)
            .ok_or_else(|| failed("export_request_unreadable", FailCode::InternalError))?;
        let answers = self
            .source
            .answers(job, &request)
            .await
            .map_err(|error| failed(error.cause, error.code))?;
        let export_id = crate::dto::typeid("exp", job.id);
        let project_id = crate::dto::typeid("prj", job.project_id);
        let files = compose(
            &ExportJob {
                export_id: &export_id,
                project_id: &project_id,
                environment: &request.environment,
                period: request.period,
                timezone: &request.timezone,
                filters: &request.filters,
                datasets: &request.datasets,
            },
            &answers,
        )
        .map_err(|_| failed("export_compose_failed", FailCode::InternalError))?;
        drop(answers);
        let plaintext_size = archive_size(&files);
        if plaintext_size > self.size_cap {
            return Err(failed("export_archive_too_large", FailCode::TooLarge));
        }
        let path = ScratchFile(
            self.scratch
                .join(format!("metrilark-export-{}.age", job.id)),
        );
        let target = path.0.clone();
        let modified = job.created_at.naive_utc();
        let written = tokio::task::spawn_blocking(move || {
            let key = ExportKey::generate();
            let size_bytes = encrypt_archive(&key, &files, modified, &target)?;
            Ok::<_, (&'static str, FailCode)>((key, size_bytes))
        })
        .await
        .map_err(|_| ("export_build_panicked", FailCode::InternalError));
        let (key, size_bytes) = written
            .and_then(|built| built)
            .map_err(|(cause, code)| failed(cause, code))?;
        Ok(BuiltFile {
            key,
            path,
            plaintext_size,
            size_bytes,
        })
    }

    async fn upload(&self, job: &RunningExport, file: &BuiltFile) -> Result<(), FailCode> {
        self.objects
            .put(&object_key(job), ExportBody::File(file.path.0.clone()))
            .await
            .map_err(|error| failed(error.code(), FailCode::InternalError))
    }

    fn ready(&self, file: &BuiltFile) -> ReadyFile {
        ReadyFile {
            identity: file.key.to_stored(),
            plaintext_size: file.plaintext_size,
            size_bytes: file.size_bytes,
        }
    }

    async fn discard(&self, job: &RunningExport) -> bool {
        match self.objects.delete(&object_key(job)).await {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(target: "metrilark_api::exports", code = "export_object_left", error = error.code(), "export object left for the janitor");
                false
            }
        }
    }
}

/// The metric and log line of one slot pass.
pub fn report(outcome: &Result<SlotRun, metrilark_storage::projects::ProjectError>) {
    match outcome {
        Ok(SlotRun::Failed {
            code: FailCode::TooLarge,
            ..
        }) => metrics::counter!(EXPORT_SIZE_CAP_TOTAL).increment(1),
        Ok(_) => {}
        Err(_) => {
            tracing::warn!(target: "metrilark_api::exports", code = "export_job_pass_failed", "export job pass failed");
        }
    }
}

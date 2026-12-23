//! `metrilark backup manifest start|done` (4-07 S7, ADR-0008 п. 10, D-8):
//! the manifests the backup wrappers write around every copy.
//!
//! `start` needs only the evidence bucket. `done` also reads the copy's
//! bucket (sha256 of every object), the ledger cursor as `cp_restore`
//! (`METRILARK__RESTORE_DB__*`) and the journal positions as `failover`
//! (`METRILARK__JOURNAL_FAILOVER_DB__*`).
use crate::backup_login::{Login, connect_failure, query_failure};
use crate::{output, settings};
use chrono::Utc;
use metrilark_core::telemetry::{self, LogFormat};
use metrilark_ops::backup::manifest::{StartManifest, Store};
use metrilark_ops::backup::{
    DoneRequest, ManifestWriteError, read_cursors, write_done, write_start,
};
use metrilark_ops::restore::cp_restore::RestoreReader;
use metrilark_storage::backup_store::S3Bucket;
use std::collections::BTreeMap;
use std::io::Read;

/// A details file is a few fields; a larger one is not ours.
const DETAILS_LIMIT: u64 = 64 * 1024;

/// `--flag value` pairs; an unknown, repeated or missing value is refused.
fn flags<'a>(args: &[&'a str], known: &[&str]) -> Result<BTreeMap<String, &'a str>, &'static str> {
    let mut parsed = BTreeMap::new();
    for pair in args.chunks(2) {
        let [flag, value] = pair else {
            return Err("invalid_arguments");
        };
        let name = flag.strip_prefix("--").filter(|name| known.contains(name));
        let Some(name) = name else {
            return Err("invalid_arguments");
        };
        if parsed.insert(name.to_owned(), *value).is_some() {
            return Err("invalid_arguments");
        }
    }
    Ok(parsed)
}

fn required<'a>(flags: &BTreeMap<String, &'a str>, name: &str) -> Result<&'a str, &'static str> {
    flags.get(name).copied().ok_or("invalid_arguments")
}

fn store(flags: &BTreeMap<String, &str>) -> Result<Store, &'static str> {
    Store::parse(required(flags, "store")?).ok_or("invalid_arguments")
}

/// `backup manifest start --store S --id ID --tool T --tool-version V --git-sha SHA`.
pub fn start(args: &[&str]) -> Result<(), &'static str> {
    let flags = flags(args, &["store", "id", "tool", "tool-version", "git-sha"])?;
    let start = StartManifest {
        backup_id: required(&flags, "id")?.to_owned(),
        store: store(&flags)?,
        tool: required(&flags, "tool")?.to_owned(),
        tool_version: required(&flags, "tool-version")?.to_owned(),
        app_git_sha: required(&flags, "git-sha")?.to_owned(),
        started_at: Utc::now(),
    };
    let (evidence, _, env) = settings::load_backup_buckets()?;
    block_on(async {
        let evidence = S3Bucket::evidence(&evidence, env)?;
        write_start(&evidence, &start)
            .await
            .map_err(|error| error.code())
    })?;
    output(&format!(
        "manifest start written: store={} id={}\n",
        start.store.as_str(),
        start.backup_id
    ))
}

/// `backup manifest done --store S --id ID --objects-prefix P [--details FILE]`.
pub fn done(args: &[&str]) -> Result<(), &'static str> {
    let flags = flags(args, &["store", "id", "objects-prefix", "details"])?;
    let request = DoneRequest {
        store: store(&flags)?,
        backup_id: required(&flags, "id")?.to_owned(),
        objects_prefix: required(&flags, "objects-prefix")?.to_owned(),
        details: match flags.get("details") {
            Some(path) => read_details(path)?,
            None => serde_json::json!({}),
        },
        now: Utc::now(),
    };
    let (evidence, source, env) = settings::load_backup_buckets()?;
    let restore = settings::load_restore()?;
    let journal = settings::load_journal_failover()?;
    let objects = block_on(async move {
        let evidence = S3Bucket::evidence(&evidence, env)?;
        let source = S3Bucket::source(&source, env)?;
        let restore = metrilark_storage::postgres::lazy_pool(&restore, "restore_db")
            .map_err(|_| "restore_credentials_invalid")?;
        let journal = metrilark_storage::postgres::lazy_pool(&journal, "journal_failover_db")
            .map_err(|_| "journal_failover_credentials_invalid")?;
        // Connect each login first, so a failure says which one and whether
        // it was the network, the login or a later query (backup_login.rs).
        for (pool, login) in [
            (&restore, Login::Restore),
            (&journal, Login::JournalFailover),
        ] {
            if let Err(error) = pool.acquire().await {
                let sqlstate = error
                    .as_database_error()
                    .and_then(|database| database.code());
                return Err(connect_failure(login, sqlstate.as_deref()));
            }
        }
        let reader = RestoreReader::new(restore);
        let result = async {
            let cursors = read_cursors(&reader, &journal).await?;
            write_done(&evidence, &source, cursors, &request).await
        }
        .await;
        reader.close().await;
        journal.close().await;
        result
            .map(|done| done.objects.len())
            .map_err(|error| done_failure(&error))
    })?;
    output(&format!("manifest done written: objects={objects}\n"))
}

fn done_failure(error: &ManifestWriteError) -> &'static str {
    match error {
        ManifestWriteError::ControlPlane(read) => query_failure(Login::Restore, read.0),
        ManifestWriteError::Journal(read) => query_failure(Login::JournalFailover, read.0),
        other => other.code(),
    }
}

fn read_details(path: &str) -> Result<serde_json::Value, &'static str> {
    let file = std::fs::File::open(path).map_err(|_| "manifest_details_unreadable")?;
    let mut text = String::new();
    file.take(DETAILS_LIMIT + 1)
        .read_to_string(&mut text)
        .map_err(|_| "manifest_details_unreadable")?;
    if text.len() as u64 > DETAILS_LIMIT {
        return Err("manifest_details_unreadable");
    }
    serde_json::from_str(&text).map_err(|_| "manifest_details_unreadable")
}

fn block_on<T>(
    work: impl std::future::Future<Output = Result<T, &'static str>>,
) -> Result<T, &'static str> {
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")?
        .block_on(work)
}

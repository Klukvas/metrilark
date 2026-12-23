//! A fresh writer process gets only its disposable ledger login via a
//! pipe, and a loopback archive fixture. The parent owns all manifest reads.
use super::*;
use metrilark_metering::archive::{
    LedgerArchiveWriter, LockPolicy,
    handoff::{Peer, serve},
};
use metrilark_ops::backup::{ArchiveWorker, ScheduledLedger, collect_scheduled_ledger};
use metrilark_storage::ledger_archive::S3LedgerArchive;
use rustix::process::{geteuid, getppid};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
    process::Stdio,
    sync::Arc,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    process::Command,
};

struct SocketDir(PathBuf);
impl Drop for SocketDir {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("wire"));
        let _ = fs::remove_dir(&self.0);
    }
}

pub(super) struct Writer {
    pub(super) database: String,
    pub(super) password: String,
}

impl Writer {
    pub(super) async fn create(db: &PgPool) -> Self {
        let database: String = sqlx::query_scalar("SELECT current_database()::text")
            .fetch_one(db)
            .await
            .unwrap();
        assert!(database.starts_with("salt_rotator_billing_"));
        let password = Uuid::new_v4().simple().to_string();
        assert_ne!(variable("PASSWORD").unwrap(), password);
        sqlx::raw_sql(AssertSqlSafe(format!(
            "ALTER ROLE ledger_writer PASSWORD '{password}'"
        )))
        .execute(db)
        .await
        .unwrap();
        Self { database, password }
    }

    async fn spawn(&self, port: u16, mode: &str) -> (SocketDir, ArchiveWorker) {
        let base = PathBuf::from("/tmp").join(format!("ledger-{}", Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
        let dir = SocketDir(base);
        let path = dir.0.join("wire");
        let listener = UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let parent = geteuid().as_raw();
        let uid = if parent == 0 { 65532 } else { parent };
        let mut command = Command::new(env::current_exe().unwrap());
        if uid != parent {
            rustix::fs::chown(&path, Some(rustix::process::Uid::from_raw(uid)), None).unwrap();
            fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o711)).unwrap();
            command.uid(uid).gid(uid);
        }
        let mut child = command
            .env_clear()
            .current_dir("/")
            .env("WRITER_SOCKET", &path)
            .env("WRITER_MODE", mode)
            .env("WRITER_OWNER", parent.to_string())
            .env("WRITER_UID", uid.to_string())
            .env("WRITER_DB", &self.database)
            .env("WRITER_DB_PORT", variable("PORT").unwrap())
            .env("WRITER_ARCHIVE_PORT", port.to_string())
            .args([
                "--ignored",
                "--exact",
                "archive_run::handoff::writer_process",
                "--nocapture",
                "--test-threads=1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        // scripts/ci/restore_live.py fails a mode that claims this child
        // and never starts it.
        writeln!(
            std::io::stdout().lock(),
            "child archive_run::handoff::writer_process started"
        )
        .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(self.password.as_bytes())
            .await
            .unwrap();
        (
            dir,
            ArchiveWorker {
                listener,
                child,
                uid,
            },
        )
    }
}

#[tokio::test]
#[ignore = "launched only by the disposable scheduled archive test"]
async fn writer_process() {
    let get = |key| env::var(key).unwrap();
    let number = |key| get(key).parse::<u32>().unwrap();
    assert_eq!(geteuid().as_raw(), number("WRITER_UID"));
    assert!(env::vars().all(|(key, _)| !key.starts_with("METRILARK")));
    let mode = get("WRITER_MODE");
    let database = get("WRITER_DB");
    assert!(database.starts_with("salt_rotator_billing_"));
    let publisher = Peer {
        uid: number("WRITER_OWNER"),
        pid: getppid()
            .unwrap()
            .as_raw_nonzero()
            .get()
            .try_into()
            .unwrap(),
    };
    let mut password = [0; 32];
    std::io::stdin().read_exact(&mut password).unwrap();
    let mut socket = UnixStream::connect(get("WRITER_SOCKET")).await.unwrap();
    if mode == "partial" {
        let mut bytes = Vec::new();
        (&mut socket)
            .take(2049)
            .read_to_end(&mut bytes)
            .await
            .unwrap();
        assert!(!bytes.is_empty());
        socket.write_all(b"{").await.unwrap();
        socket.shutdown().await.unwrap();
        return;
    }
    let options = PgConnectOptions::new_without_pgpass()
        .host("127.0.0.1")
        .port(get("WRITER_DB_PORT").parse().unwrap())
        .username("ledger_writer")
        .database(&database)
        .password(std::str::from_utf8(&password).unwrap());
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    let role: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(role, "ledger_writer");
    let port: u16 = get("WRITER_ARCHIVE_PORT").parse().unwrap();
    let writer = archive_writer(pool.clone(), port);
    let result = Box::pin(serve(socket, publisher, &writer)).await;
    if mode == "wrong-user" {
        assert!(result.is_err());
        return;
    }
    let run = result.unwrap();
    assert_eq!(
        run.into_written().len(),
        if mode == "first" { 14 } else { 0 }
    );
    pool.close().await;
    match mode.as_str() {
        "exit" => std::process::exit(76),
        "drift" => {
            let mut channel = std::io::stdout().lock();
            channel.write_all(b"\narchive-finished\n").unwrap();
            channel.flush().unwrap();
            drop(channel);
            let mut release = [0];
            std::io::stdin().read_exact(&mut release).unwrap();
            assert_eq!(release, [1]);
        }
        "first" | "retry" => {}
        _ => panic!("invalid fixture mode"),
    }
}

pub(super) async fn exercise(
    db: &PgPool,
    bucket: &Bucket,
    clients: &Clients,
    restore: &RestoreReader,
    journal: &PgPool,
    start: &StartManifest,
) -> ScheduledLedger {
    let writer = Writer::create(db).await;
    let collect = async |worker| {
        Box::pin(collect_scheduled_ledger(
            &clients.evidence,
            restore,
            journal,
            start,
            worker,
        ))
        .await
    };
    for mode in ["wrong-user", "partial"] {
        let (_dir, mut worker) = writer.spawn(bucket.port, mode).await;
        if mode == "wrong-user" {
            worker.uid += 1;
        }
        assert!(matches!(
            collect(worker).await,
            Err(ManifestWriteError::Unconfirmed)
        ));
        assert_eq!(bucket.count(), 1);
    }
    let (_dir, first) = writer.spawn(bucket.port, "first").await;
    let original = collect(first).await.unwrap();
    assert_eq!(bucket.count(), 29);
    let (_dir, failed) = writer.spawn(bucket.port, "exit").await;
    assert!(matches!(
        collect(failed).await,
        Err(ManifestWriteError::Unconfirmed)
    ));
    assert_eq!(bucket.count(), 29);

    // Child exit is part of the proof. Move the seal after the complete
    // response but before a clean exit, then check the independent reread.
    let (_dir, mut race) = writer.spawn(bucket.port, "drift").await;
    let mut lines = BufReader::new(race.child.stdout.take().unwrap()).lines();
    let mut release = race.child.stdin.take().unwrap();
    let change = async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if line == "archive-finished" {
                execute(db,"UPDATE public.ledger_cursor SET sealed_until=sealed_until-interval '1 hour' WHERE epoch=1").await;
                release.write_all(&[1]).await.unwrap();
                return;
            }
        }
        panic!("no completion before writer exit")
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        tokio::join!(collect(race), change)
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(ManifestWriteError::Unconfirmed)));
    assert_eq!(bucket.count(), 29);
    sqlx::query("UPDATE public.ledger_cursor SET sealed_until=$1 WHERE epoch=1")
        .bind(original.sealed_until())
        .execute(db)
        .await
        .unwrap();
    // Two concurrent starts share an instant, a seal and the very same
    // immutable daily objects. Neither completion can authorize the other.
    let mut second = start.clone();
    second.backup_id = "scheduled-other".to_owned();
    write_start(&clients.evidence, &second).await.unwrap();
    let (_dir, worker) = writer.spawn(bucket.port, "retry").await;
    let (_other_dir, other) = writer.spawn(bucket.port, "retry").await;
    let (retry, parallel) = tokio::join!(
        collect(worker),
        Box::pin(collect_scheduled_ledger(
            &clients.evidence,
            restore,
            journal,
            &second,
            other
        ))
    );
    let retry = retry.unwrap();
    let parallel = parallel.unwrap();
    for (wrong, run) in [(&second, &retry), (start, &parallel)] {
        assert_eq!(
            Box::pin(write_scheduled_ledger(
                &clients.evidence,
                &clients.archive,
                restore,
                journal,
                wrong,
                run
            ))
            .await,
            Err(ManifestWriteError::Unconfirmed)
        );
    }
    assert_eq!(bucket.count(), 30);
    assert_eq!(original.from_day(), retry.from_day());
    assert_eq!(original.through_day(), retry.through_day());
    assert_eq!(original.sealed_until(), retry.sealed_until());
    retry
}

pub(super) fn archive_writer(pool: PgPool, port: u16) -> LedgerArchiveWriter {
    let settings = json!({
        "endpoint":format!("http://127.0.0.1:{port}"),"bucket":"restore",
        "region":"us-east-1","enabled":true,"access_key_id":{"value":"fixture-writer"},
        "secret_access_key":{"value":Uuid::new_v4()}
    });
    let config = serde_json::from_value(settings).unwrap();
    let archive = S3LedgerArchive::from_config(
        &config,
        Some(serde_json::from_value(json!("test")).unwrap()),
    )
    .unwrap();
    LedgerArchiveWriter::new(
        pool,
        Arc::new(archive),
        LockPolicy::Substitute { lock_seconds: 7 },
    )
}

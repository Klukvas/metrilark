//! Test executable entrypoints. Only the root parent may supply a job.
use super::*;
use metrilark_metering::archive::handoff::{self as wire, Peer};
use rustix::process::{getegid, getgroups, getppid};
use serde::de::DeserializeOwned;
use std::os::fd::AsFd;
use tokio::net::UnixListener;

async fn input<T: DeserializeOwned>(uid: u32) -> (UnixStream, Profile, Installation, T) {
    assert!(cfg!(target_os = "linux") && geteuid().as_raw() == uid);
    assert_eq!(getegid().as_raw(), uid);
    assert!(getgroups().unwrap().is_empty());
    assert!(env::vars_os().next().is_none());
    credentials::check_args(uid);
    assert!(
        fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .any(|l| l.split_whitespace().eq(["CapEff:", "0000000000000000"]))
    );
    let fd = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
    let socket = Pair::from(fd);
    socket.set_nonblocking(true).unwrap();
    let mut control = UnixStream::from_std(socket).unwrap();
    let parent = control.peer_cred().unwrap();
    assert_eq!(parent.uid(), 0);
    assert_eq!(
        parent.pid(),
        Some(getppid().unwrap().as_raw_nonzero().get())
    );
    private(parent.pid().unwrap().try_into().unwrap());
    let profile: Profile = read_frame(&mut control).await;
    let installation = profile.pin();
    let (own, other) = if uid == WORKER_UID {
        (Program::Writer, Program::Publisher)
    } else {
        (Program::Publisher, Program::Writer)
    };
    installation.verify_process(own).unwrap();
    assert!(installation.verify_process(other).is_err());
    let installation = if uid == READER {
        installation
    } else {
        installation.with_credentials().unwrap()
    };
    control.write_u8(b'R').await.unwrap();
    let value = read_frame(&mut control).await;
    if installation.check().is_err() {
        std::process::exit(REFUSED);
    }
    credentials::isolation(uid, &installation);
    (control, profile, installation, value)
}

async fn read_frame<T: DeserializeOwned>(control: &mut UnixStream) -> T {
    let Ok(length) = control.read_u16().await else {
        std::process::exit(REFUSED)
    };
    assert!((1..=2048).contains(&length));
    let mut data = vec![0; usize::from(length)];
    control.read_exact(&mut data).await.unwrap();
    let Ok(value) = serde_json::from_slice(&data) else {
        panic!("invalid job")
    };
    value
}

fn private(pid: u32) {
    let error =
        fs::File::open(format!("/proc/{pid}/environ")).expect_err("foreign environment readable");
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
}

async fn connect(
    installation: &Installation,
    database: &str,
    port: u16,
    login: ArchiveLogin,
) -> PgPool {
    let role = login.user();
    let options = PgConnectOptions::new_without_pgpass()
        .host("127.0.0.1")
        .port(port)
        .database(database);
    let credential = installation.authenticate(login).unwrap();
    let options = metrilark_storage::postgres::with_login(options, &credential);
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    let (session,admin,creates,roles):(String,bool,bool,bool)=sqlx::query_as(
        "SELECT session_user::text,rolsuper,rolcreatedb,rolcreaterole FROM pg_roles WHERE rolname=session_user"
    ).fetch_one(&pool).await.unwrap();
    assert_eq!(session, role);
    assert!(!admin && !creates && !roles);
    pool
}

#[tokio::test]
#[ignore = "root-launched disposable Linux publisher only"]
async fn publish() {
    let (mut control, registration, installation, job) = input::<Publish>(PUBLISHER).await;
    private(job.peer);
    let path = registration
        .root()
        .join(job.attempt.to_string())
        .join("wire");
    let listener = UnixListener::bind(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o620)).unwrap();
    let db = connect(
        &installation,
        &registration.database,
        5432,
        ArchiveLogin::ControlObserver,
    )
    .await;
    let journal = connect(
        &installation,
        &registration.journal,
        5444,
        ArchiveLogin::JournalObserver,
    )
    .await;
    for (pool, query) in [
        (
            &db,
            "SELECT has_table_privilege('public.usage_ledger','SELECT') OR has_table_privilege('public.ledger_cursor','UPDATE')",
        ),
        (
            &journal,
            "SELECT has_column_privilege('journal.event','payload','SELECT') OR has_table_privilege('journal.journal_cursor','UPDATE')",
        ),
    ] {
        let granted: bool = sqlx::query_scalar(query).fetch_one(pool).await.unwrap();
        assert!(!granted);
    }
    let restore = RestoreReader::new(db.clone());
    let clients = Clients::new(registration.port);
    control.write_u8(1).await.unwrap();
    let result = Box::pin(supervision::collect(
        &clients.evidence,
        &restore,
        &journal,
        &job.start,
        listener,
        control,
        installation,
    ))
    .await;
    let run = match result {
        Ok(run) => run,
        Err(ManifestWriteError::Unconfirmed) => std::process::exit(REFUSED),
        Err(error) => panic!("unexpected collection failure {error:?}"),
    };
    assert!(registration.registered());
    let written = Box::pin(write_scheduled_ledger(
        &clients.evidence,
        &clients.archive,
        &restore,
        &journal,
        &job.start,
        &run,
    ))
    .await;
    match written {
        Ok(done) => assert_eq!(done.objects.len(), 28),
        Err(ManifestWriteError::Unconfirmed) => std::process::exit(REFUSED),
        Err(ManifestWriteError::Bucket(_) | ManifestWriteError::AlreadyWritten) => {
            std::process::exit(UNCERTAIN)
        }
        Err(error) => panic!("unexpected publication failure {error:?}"),
    }
    db.close().await;
    journal.close().await;
}

#[tokio::test]
#[ignore = "root-launched disposable Linux writer only"]
async fn write_days() {
    let (mut control, registration, installation, job) = input::<WriteDays>(WORKER_UID).await;
    private(job.peer);
    if job.case == Case::Cancel {
        control.write_u8(2).await.unwrap();
        std::future::pending::<()>().await;
    }
    let path = registration
        .root()
        .join(job.attempt.to_string())
        .join("wire");
    let mut socket = UnixStream::connect(&path).await.unwrap();
    if job.case == Case::Stall {
        let mut bytes = Vec::new();
        (&mut socket)
            .take(2049)
            .read_to_end(&mut bytes)
            .await
            .unwrap();
        assert!(!bytes.is_empty() && bytes.len() <= 2048);
        socket.write_all(b"{}").await.unwrap();
        control.write_u8(2).await.unwrap();
        std::future::pending::<()>().await;
    }
    let pool = connect(
        &installation,
        &registration.database,
        5432,
        ArchiveLogin::Writer,
    )
    .await;
    let writer = handoff::archive_writer(pool.clone(), registration.port);
    let peer = Peer {
        uid: PUBLISHER,
        pid: job.peer,
    };
    let run = Box::pin(wire::serve(socket, peer, &writer)).await.unwrap();
    assert_eq!(
        run.into_written().len(),
        if job.case == Case::PublisherLost {
            14
        } else {
            0
        }
    );
    pool.close().await;
    installation.check().unwrap();
    match job.case {
        Case::WriterFailed => std::process::exit(FAILED),
        Case::Changed
        | Case::PublisherLost
        | Case::SameProfile
        | Case::SameWriter
        | Case::SamePublisher
        | Case::WriterLogin
        | Case::ControlLogin
        | Case::JournalLogin
        | Case::RestoredProfile => {
            control.write_u8(3).await.unwrap();
            assert_eq!(control.read_u8().await.unwrap(), 4);
        }
        Case::Normal | Case::LostPut | Case::BeforePut | Case::AfterPut => {}
        _ => panic!("cancelled job reached completion"),
    }
}

#[tokio::test]
#[ignore = "root-launched disposable Linux readback only"]
async fn read_back() {
    let (mut control, registration, installation, job) = input::<ReadBack>(READER).await;
    assert_eq!(control.read(&mut [0]).await.unwrap(), 0);
    let clients = Clients::new(registration.port);
    let digest = Box::pin(metrilark_ops::backup::confirm_ledger_publication(
        &clients.evidence,
        &clients.archive,
        &job.start,
    ))
    .await;

    installation.check().unwrap();
    match digest {
        Ok(digest) => control.write_all(&digest).await.unwrap(),
        Err(ManifestWriteError::Unconfirmed) => std::process::exit(REFUSED),
        Err(error) => panic!("unexpected publication readback error {error:?}"),
    }
}

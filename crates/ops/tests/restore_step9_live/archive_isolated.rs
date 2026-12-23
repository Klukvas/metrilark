//! Private supervisor in the disposable, network-isolated Linux test.
//! Neither child inherits the fixture environment, the other login, nor
//! the administrator connection used to create the two databases.
use super::*;
use metrilark_ingestion::actor_socket::WORKER_UID;
use metrilark_ops::backup::supervision::{
    self, ArchiveLogin, Installation, PUBLISHER_UID as PUBLISHER, Program,
};
use rustix::process::{Gid, Uid, geteuid};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, MetadataExt, PermissionsExt},
            net::UnixStream as Pair,
        },
    },
    path::PathBuf,
    process::Stdio,
    time::Duration as Wait,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    process::{Child, Command},
    time::timeout,
};

#[path = "archive_children.rs"]
mod children;
#[path = "archive_installation.rs"]
mod install;

#[path = "archive_credentials.rs"]
mod credentials;

const READER: u32 = 22005;
const REFUSED: i32 = 73;
const UNCERTAIN: i32 = 74;
const FAILED: i32 = 76;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
enum Case {
    Cancel,
    Stall,
    PublisherLost,
    WriterFailed,
    Changed,
    SameProfile,
    SameWriter,
    SamePublisher,
    WriterLogin,
    ControlLogin,
    JournalLogin,
    RestoredProfile,
    BeforePut,
    AfterPut,
    LostPut,
    Normal,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    registration: Uuid,
    publisher: u32,
    worker: u32,
    database: String,
    journal: String,
    port: u16,
}

impl Profile {
    fn root(&self) -> PathBuf {
        PathBuf::from("/tmp").join(format!("iso-{}", self.registration))
    }
    fn file(&self) -> PathBuf {
        PathBuf::from("/opt/metrilark-archive/profile")
    }
    fn try_pin(&self) -> Option<Installation> {
        if self.publisher != PUBLISHER
            || self.worker != WORKER_UID
            || self.registration.is_nil()
            || !self.database.starts_with("salt_rotator_billing_")
            || !self.journal.starts_with("step9_")
        {
            return None;
        }
        Installation::pin(&serde_json::to_vec(self).ok()?).ok()
    }
    fn pin(&self) -> Installation {
        self.try_pin().unwrap()
    }
    fn registered(&self) -> bool {
        self.try_pin().is_some()
    }
    fn install(&self) {
        fs::DirBuilder::new()
            .mode(0o711)
            .create(self.root())
            .unwrap();
        fs::set_permissions(self.root(), fs::Permissions::from_mode(0o711)).unwrap();
        fs::File::create_new(self.file())
            .unwrap()
            .write_all(&serde_json::to_vec(self).unwrap())
            .unwrap();
        fs::set_permissions(self.file(), fs::Permissions::from_mode(0o444)).unwrap();
        assert!(self.registered());
    }
}

struct Fixture {
    profile: Profile,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        credentials::remove();
        let _ = fs::remove_file(self.profile.file());
        let _ = fs::remove_dir(self.profile.root());
    }
}

struct Directory(PathBuf);
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("wire"));
        let _ = fs::remove_dir(&self.0);
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Publish {
    attempt: Uuid,
    peer: u32,
    start: StartManifest,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteDays {
    attempt: Uuid,
    peer: u32,
    case: Case,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadBack {
    start: StartManifest,
}

enum Actor {
    Publisher,
    Writer,
    ReadBack,
}

fn launch(installation: &Installation, actor: Actor) -> (Child, UnixStream) {
    let role = if matches!(actor, Actor::Writer) {
        Program::Writer
    } else {
        Program::Publisher
    };
    let (uid, name) = match actor {
        Actor::Publisher => (PUBLISHER, "archive_run::isolated::children::publish"),
        Actor::Writer => (WORKER_UID, "archive_run::isolated::children::write_days"),
        Actor::ReadBack => (READER, "archive_run::isolated::children::read_back"),
    };
    let (a, b) = Pair::pair().unwrap();
    a.set_nonblocking(true).unwrap();
    let executable = installation.executable(role).unwrap();
    let child = Command::new(format!("/proc/self/fd/{}", executable.as_raw_fd()))
        .uid(uid)
        .gid(uid)
        .env_clear()
        .current_dir("/")
        .args([
            "--ignored",
            "--exact",
            name,
            "--nocapture",
            "--test-threads=1",
        ])
        .stdin(Stdio::from(OwnedFd::from(b)))
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    // scripts/ci/restore_live.py fails a mode that claims this child and
    // never starts it.
    writeln!(std::io::stdout().lock(), "child {name} started").unwrap();
    (child, UnixStream::from_std(a).unwrap())
}

async fn send(control: &mut UnixStream, message: &impl Serialize) {
    let bytes = serde_json::to_vec(message).unwrap();
    assert!(bytes.len() <= 2048);
    control
        .write_u16(bytes.len().try_into().unwrap())
        .await
        .unwrap();
    control.write_all(&bytes).await.unwrap();
}

// The first frame contains no logins. The child confirms its own
// executable and registration before the supervisor sends a job.
async fn ready(stream: &mut UnixStream, profile: &Profile) {
    send(stream, profile).await;
    assert_eq!(stream.read_u8().await.unwrap(), b'R');
}

impl Fixture {
    async fn create(db: &PgPool, port: u16) -> Self {
        assert!(cfg!(target_os = "linux") && geteuid().is_root());
        assert_eq!(variable("HOST").as_deref(), Some("127.0.0.1"));
        assert_eq!(variable("PORT").as_deref(), Some("5432"));
        assert_eq!(env::var("METRILARK_TEST_STEP9_PORT").unwrap(), "5444");
        let writer = handoff::Writer::create(db).await;
        let control = Uuid::new_v4().simple().to_string();
        let observer = credentials::observer();
        let passwords = [
            &writer.password,
            &control,
            &observer,
            &variable("PASSWORD").unwrap(),
            &env::var("METRILARK_TEST_STEP9_PASSWORD").unwrap(),
        ];
        for (i, p) in passwords.iter().enumerate() {
            assert!(p.len() >= 32 && !passwords[..i].contains(p));
        }
        sqlx::raw_sql(AssertSqlSafe(format!(
            "
            CREATE ROLE archive_observer LOGIN PASSWORD '{control}';
            GRANT USAGE ON SCHEMA public TO archive_observer;
            GRANT SELECT ON public.ledger_cursor TO archive_observer;
            GRANT SELECT (registry_seq) ON public.deletion_registry TO archive_observer;
            GRANT SELECT (lifecycle_seq) ON public.lifecycle_event TO archive_observer;
        "
        )))
        .execute(db)
        .await
        .unwrap();
        let profile = Profile {
            registration: Uuid::new_v4(),
            publisher: PUBLISHER,
            worker: WORKER_UID,
            database: writer.database,
            journal: env::var("METRILARK_TEST_STEP9_DATABASE").unwrap(),
            port,
        };
        credentials::install(&writer.password, &control);
        profile.install();
        credentials::preflight(&profile);
        credentials::rotate_before_job(&profile).await;
        install::preflight(&profile);
        install::cancel_before_job(&profile).await;
        Self { profile }
    }

    async fn read_back(&self, start: &StartManifest) -> Option<[u8; 32]> {
        assert!(self.profile.registered());
        let installation = self.profile.pin();
        let (mut child, mut control) = launch(&installation, Actor::ReadBack);
        ready(&mut control, &self.profile).await;
        installation.check().unwrap();
        let pid = child.id().unwrap();
        send(
            &mut control,
            &ReadBack {
                start: start.clone(),
            },
        )
        .await;
        control.shutdown().await.unwrap();
        let exit = timeout(Wait::from_secs(20), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(!fs::exists(format!("/proc/{pid}")).unwrap());
        let mut bytes = Vec::new();
        control.take(33).read_to_end(&mut bytes).await.unwrap();
        assert!(self.profile.registered());
        installation.check().unwrap();
        if exit.code() == Some(REFUSED) {
            assert!(bytes.is_empty());
            return None;
        }
        assert!(exit.success());
        Some(bytes.try_into().unwrap())
    }

    async fn run(&self, start: &StartManifest, case: Case) -> bool {
        let Some(installation) = self
            .profile
            .try_pin()
            .and_then(|pin| pin.with_credentials().ok())
        else {
            return false;
        };
        let attempt = Uuid::new_v4();
        let base = self.profile.root().join(attempt.to_string());
        fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
        let directory = Directory(base.clone());
        rustix::fs::chown(
            &base,
            Some(Uid::from_raw(PUBLISHER)),
            Some(Gid::from_raw(WORKER_UID)),
        )
        .unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o2710)).unwrap();
        let (mut publisher, mut control) = launch(&installation, Actor::Publisher);
        let (mut worker, mut signal) = launch(&installation, Actor::Writer);
        ready(&mut control, &self.profile).await;
        ready(&mut signal, &self.profile).await;
        installation.check().unwrap();
        let publisher_pid = publisher.id().unwrap();
        let writer = worker.id().unwrap();
        send(
            &mut control,
            &Publish {
                attempt,
                peer: writer,
                start: start.clone(),
            },
        )
        .await;
        assert_eq!(control.read_u8().await.unwrap(), 1);
        let metadata = fs::symlink_metadata(base.join("wire")).unwrap();
        assert_eq!(
            (metadata.uid(), metadata.gid(), metadata.mode() & 0o7777),
            (PUBLISHER, WORKER_UID, 0o620)
        );
        installation.check().unwrap();
        send(
            &mut signal,
            &WriteDays {
                attempt,
                peer: publisher_pid,
                case,
            },
        )
        .await;
        let witness = supervision::oversee(control, &mut worker, start, &installation);
        match case {
            Case::Cancel | Case::Stall => {
                tokio::select! {
                    result=witness=>panic!("early completion {result:?}"),
                    ready=signal.read_u8()=>assert_eq!(ready.unwrap(),2),
                }
                // Dropping the parent endpoint must unblock the publisher
                // even though the writer stays alive until it has exited.
                assert_eq!(publisher.wait().await.unwrap().code(), Some(REFUSED));
                assert!(worker.try_wait().unwrap().is_none());
                worker.kill().await.unwrap();
            }
            Case::PublisherLost
            | Case::Changed
            | Case::SameProfile
            | Case::SameWriter
            | Case::SamePublisher
            | Case::WriterLogin
            | Case::ControlLogin
            | Case::JournalLogin
            | Case::RestoredProfile => {
                let target = match case {
                    Case::SameWriter => PathBuf::from("/opt/metrilark-archive/writer"),
                    Case::SamePublisher => PathBuf::from("/opt/metrilark-archive/publisher"),
                    Case::WriterLogin => credentials::path(ArchiveLogin::Writer),
                    Case::ControlLogin => credentials::path(ArchiveLogin::ControlObserver),
                    Case::JournalLogin => credentials::path(ArchiveLogin::JournalObserver),
                    _ => self.profile.file(),
                };
                let original = target.with_extension("old");
                let interrupt = async {
                    assert_eq!(signal.read_u8().await.unwrap(), 3);
                    if case == Case::PublisherLost {
                        publisher.kill().await.unwrap();
                    } else {
                        fs::rename(&target, &original).unwrap();
                        if case == Case::Changed {
                            let mut changed = self.profile.clone();
                            changed.port = 1;
                            fs::write(self.profile.file(), serde_json::to_vec(&changed).unwrap())
                                .unwrap();
                            fs::set_permissions(
                                self.profile.file(),
                                fs::Permissions::from_mode(0o444),
                            )
                            .unwrap();
                        } else {
                            fs::copy(&original, &target).unwrap();
                            if matches!(
                                case,
                                Case::WriterLogin | Case::ControlLogin | Case::JournalLogin
                            ) {
                                credentials::restore_owner(&original, &target);
                                self.profile.pin().with_credentials().unwrap();
                            }
                            assert!(self.profile.registered());
                            if case == Case::RestoredProfile {
                                fs::rename(&original, &target).unwrap();
                            }
                        }
                        assert!(installation.check().is_err());
                    }
                    if let Err(error) = signal.write_u8(4).await {
                        // The supervisor can reap the writer immediately when
                        // it sees EOF before the publisher sends its challenge.
                        assert_eq!(case, Case::PublisherLost);
                        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
                    }
                };
                let (result, ()) = tokio::join!(witness, interrupt);
                assert_eq!(result, Err(ManifestWriteError::Unconfirmed));
                if case != Case::PublisherLost {
                    assert_eq!(publisher.wait().await.unwrap().code(), Some(REFUSED));
                    if !matches!(case, Case::Changed | Case::RestoredProfile) {
                        fs::rename(&original, &target).unwrap();
                    }
                }
            }
            _ => {
                let result = witness.await;
                let exit = publisher.wait().await.unwrap().code();
                if case == Case::WriterFailed {
                    assert_eq!(result, Err(ManifestWriteError::Unconfirmed));
                    assert_eq!(worker.wait().await.unwrap().code(), Some(FAILED));
                    assert_eq!(exit, Some(REFUSED));
                } else {
                    result.unwrap();
                    assert_eq!(
                        exit,
                        Some(match case {
                            Case::LostPut => UNCERTAIN,
                            Case::BeforePut | Case::AfterPut => REFUSED,
                            _ => 0,
                        })
                    );
                }
            }
        }
        for pid in [publisher_pid, writer] {
            assert!(!fs::exists(format!("/proc/{pid}")).unwrap());
        }
        drop(directory);
        assert!(!fs::exists(base).unwrap());
        true
    }
}

pub(super) async fn exercise(db: &PgPool, day: NaiveDate) -> (Bucket, PlannedLedger) {
    let bucket = Bucket::start();
    let fixture = Fixture::create(db, bucket.port).await;
    let clients = Clients::new(bucket.port);
    let mut start = StartManifest {
        backup_id: "isolated".into(),
        store: Store::Ledger,
        tool: "test".into(),
        tool_version: "1".into(),
        app_git_sha: "01234567".into(),
        started_at: Utc::now(),
    };
    write_start(&clients.evidence, &start).await.unwrap();
    let run = async |start: &StartManifest, case| {
        timeout(Wait::from_secs(22), Box::pin(fixture.run(start, case)))
            .await
            .unwrap()
    };
    for case in [
        Case::Cancel,
        Case::Stall,
        Case::PublisherLost,
        Case::WriterFailed,
        Case::SameProfile,
        Case::SameWriter,
        Case::SamePublisher,
        Case::RestoredProfile,
        Case::WriterLogin,
        Case::ControlLogin,
        Case::JournalLogin,
        Case::Changed,
    ] {
        assert!(run(&start, case).await);
        assert_eq!(
            bucket.count(),
            if matches!(case, Case::Cancel | Case::Stall) {
                1
            } else {
                29
            }
        );
    }
    assert!(!run(&start, Case::Normal).await);
    assert_eq!(bucket.count(), 29);
    fs::rename(
        fixture.profile.file().with_extension("old"),
        fixture.profile.file(),
    )
    .unwrap();
    assert!(fixture.read_back(&start).await.is_none());
    let key = copy_done(Store::Ledger, &start.backup_id);
    for login in [
        None,
        Some(ArchiveLogin::Writer),
        Some(ArchiveLogin::ControlObserver),
        Some(ArchiveLogin::JournalObserver),
    ] {
        install::interrupt(&fixture, &bucket, &start, Case::BeforePut, login).await;
        assert_eq!(bucket.count(), 29);
        assert!(fixture.read_back(&start).await.is_none());
    }
    bucket.fault(Some((key, Fault::LostPut)));
    assert!(run(&start, Case::LostPut).await);
    assert_eq!(bucket.count(), 30);
    bucket.fault(None);
    let now = Utc::now();
    let copy = Box::pin(PlannedLedger::select(
        &clients.evidence,
        &clients.versions,
        now,
        now,
    ))
    .await
    .unwrap();
    assert_eq!(
        (copy.copy().pin().from, copy.copy().pin().through),
        (day - Duration::days(13), day)
    );
    assert_eq!(copy.copy().pin().point.backup_id, start.backup_id);
    let digest = copy.copy().pin().manifest_sha256;
    assert_eq!(fixture.read_back(&start).await, Some(digest));
    credentials::read_without_passwords(&fixture, &start, digest).await;
    let mut wrong = start.clone();
    wrong.tool_version = "other".to_string();
    assert!(fixture.read_back(&wrong).await.is_none());
    for (key, fault) in [
        (copy_done(Store::Ledger, &start.backup_id), Fault::Changed),
        (done_key(day), Fault::Missing),
        (object_key(day), Fault::WrongVersion),
        (object_key(day - Duration::days(13)), Fault::Drift),
    ] {
        bucket.fault(Some((key, fault)));
        assert!(fixture.read_back(&start).await.is_none(), "{fault:?}");
        assert!(bucket.visits() > 0);
        assert_eq!(bucket.count(), 30);
    }
    bucket.fault(None);
    let original = start.clone();
    start.backup_id = "isolated-next".into();
    start.started_at = Utc::now();
    write_start(&clients.evidence, &start).await.unwrap();
    assert!(run(&start, Case::Normal).await);
    assert_eq!(bucket.count(), 32);
    let later = Utc::now();
    let latest = Box::pin(PlannedLedger::select(
        &clients.evidence,
        &clients.versions,
        later,
        later,
    ))
    .await
    .unwrap();
    assert_eq!(latest.copy().pin().point.backup_id, start.backup_id);
    assert_ne!(
        copy.copy().pin().manifest_sha256,
        latest.copy().pin().manifest_sha256
    );
    start.backup_id = "isolated-uncertain".into();
    start.started_at = Utc::now();
    write_start(&clients.evidence, &start).await.unwrap();
    install::interrupt(&fixture, &bucket, &start, Case::AfterPut, None).await;
    assert_eq!(bucket.count(), 34);
    assert!(fixture.read_back(&start).await.is_some());
    // Only the original selection can cross the database replacement.
    bucket.freeze();
    assert_eq!(fixture.read_back(&original).await, Some(digest));
    assert_eq!(bucket.count(), 34);
    writeln!(std::io::stdout().lock(), "isolated archive checks passed").unwrap();
    (bucket, copy)
}

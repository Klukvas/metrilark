//! Only the disposable Linux supervisor prepares credentials. No values
//! are serialized into the profile, child arguments or job messages.
use super::*;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const ROOT: &str = "/run/metrilark-archive";
const LOGINS: [ArchiveLogin; 3] = [
    ArchiveLogin::Writer,
    ArchiveLogin::ControlObserver,
    ArchiveLogin::JournalObserver,
];

pub(super) fn path(login: ArchiveLogin) -> PathBuf {
    Path::new(ROOT).join(login.file())
}

pub(super) fn observer() -> String {
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap();
    assert!(mounts.lines().any(|line| {
        line.split_whitespace().nth(4) == Some(ROOT) && line.contains(" - tmpfs ")
    }));
    let file = path(ArchiveLogin::JournalObserver);
    let meta = fs::symlink_metadata(&file).unwrap();
    assert!(meta.is_file() && meta.len() == 48 && meta.nlink() == 1);
    assert_eq!(
        (meta.uid(), meta.gid(), meta.mode() & 0o7777),
        (PUBLISHER, PUBLISHER, 0o400)
    );
    fs::read_to_string(file).unwrap()
}

fn owner(file: &Path, uid: u32, gid: u32) {
    rustix::fs::chown(file, Some(Uid::from_raw(uid)), Some(Gid::from_raw(gid))).unwrap();
}

pub(super) fn restore_owner(original: &Path, target: &Path) {
    let meta = fs::metadata(original).unwrap();
    owner(target, meta.uid(), meta.gid());
}

pub(super) fn install(writer: &str, control: &str) {
    for (login, password) in [
        (ArchiveLogin::Writer, writer),
        (ArchiveLogin::ControlObserver, control),
    ] {
        let file = path(login);
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o400)
            .open(&file)
            .unwrap()
            .write_all(password.as_bytes())
            .unwrap();
        owner(&file, login.uid(), login.uid());
    }
}

pub(super) fn remove() {
    for login in LOGINS {
        let _ = fs::remove_file(path(login));
    }
}

pub(super) fn preflight(profile: &Profile) {
    use metrilark_ops::restore::services::profile::Login;
    let writer = ArchiveLogin::Writer;
    assert_eq!(writer.user(), Login::Ledger.user());
    assert_eq!(
        Path::new(Login::Ledger.password_file())
            .file_name()
            .unwrap(),
        writer.file()
    );
    assert_ne!(Path::new(Login::Ledger.password_file()), path(writer));
    assert_ne!(ArchiveLogin::JournalObserver.user(), Login::Sampler.user());
    let pin = || profile.pin().with_credentials();
    assert!(pin().unwrap().with_credentials().is_err());
    let old = Path::new(ROOT).join("prior");
    for login in LOGINS {
        let file = path(login);
        let id = login.uid();
        // Repeat within the same clock tick. Metadata alone may be
        // identical, and a second check must not clear a prior refusal.
        for _ in 0..16 {
            let held = pin().unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
            assert!(held.check().is_err());
            assert!(held.check().is_err());
        }
        let held = pin().unwrap();
        for mode in [0o600, 0o440, 0o404, 0o4400] {
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            assert!(pin().is_err());
        }
        fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
        for (uid, gid) in [(0, id), (id, 0)] {
            owner(&file, uid, gid);
            assert!(pin().is_err());
        }
        owner(&file, id, id);
        fs::hard_link(&file, &old).unwrap();
        assert!(pin().is_err());
        fs::remove_file(&old).unwrap();
        fs::rename(&file, &old).unwrap();
        assert!(pin().is_err());
        std::os::unix::fs::symlink(&old, &file).unwrap();
        assert!(pin().is_err());
        fs::remove_file(&file).unwrap();
        for size in [0, 513] {
            fs::write(&file, vec![b'a'; size]).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
            owner(&file, id, id);
            assert!(pin().is_err());
            fs::remove_file(&file).unwrap();
        }
        fs::rename(&old, &file).unwrap();
        assert!(held.check().is_err());
        pin().unwrap().check().unwrap();
    }
}

pub(super) fn check_args(uid: u32) {
    let name = match uid {
        PUBLISHER => "archive_run::isolated::children::publish",
        WORKER_UID => "archive_run::isolated::children::write_days",
        READER => "archive_run::isolated::children::read_back",
        _ => panic!("unexpected account"),
    };
    let mut args = env::args();
    assert!(
        args.next()
            .unwrap()
            .strip_prefix("/proc/self/fd/")
            .is_some_and(|fd| fd.parse::<u32>().is_ok())
    );
    assert!(args.eq([
        "--ignored",
        "--exact",
        name,
        "--nocapture",
        "--test-threads=1"
    ]));
}

pub(super) fn isolation(uid: u32, installation: &Installation) {
    for login in LOGINS {
        if login.uid() != uid {
            let error = fs::File::open(path(login)).unwrap_err();
            assert!(
                error.kind() == std::io::ErrorKind::PermissionDenied
                    || (uid == READER && error.kind() == std::io::ErrorKind::NotFound)
            );
            assert!(installation.authenticate(login).is_err());
        }
    }
    let file = metrilark_ops::restore::services::profile::Login::Ledger.password_file();
    assert_eq!(
        fs::File::open(file).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
}

pub(super) async fn read_without_passwords(
    fixture: &Fixture,
    start: &StartManifest,
    digest: [u8; 32],
) {
    for login in LOGINS {
        let file = path(login);
        fs::rename(&file, file.with_extension("disabled")).unwrap();
    }
    assert!(fixture.profile.pin().with_credentials().is_err());
    assert_eq!(fixture.read_back(start).await, Some(digest));
    for login in LOGINS {
        let file = path(login);
        fs::rename(file.with_extension("disabled"), &file).unwrap();
    }
}

// Even if the supervisor sends a job after rotation, the child's initial
// metadata handles must prevent opening a new login with the old job.
pub(super) async fn rotate_before_job(profile: &Profile) {
    let installation = profile.pin().with_credentials().unwrap();
    let (mut child, mut control) = launch(&installation, Actor::Writer);
    ready(&mut control, profile).await;
    let file = path(ArchiveLogin::Writer);
    let old = file.with_extension("prior");
    fs::rename(&file, &old).unwrap();
    fs::copy(&old, &file).unwrap();
    restore_owner(&old, &file);
    assert!(installation.check().is_err());
    send(
        &mut control,
        &WriteDays {
            attempt: Uuid::new_v4(),
            peer: std::process::id(),
            case: Case::Normal,
        },
    )
    .await;
    let status = timeout(Wait::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.code(), Some(REFUSED));
    fs::rename(old, file).unwrap();
    assert!(installation.check().is_err());
}

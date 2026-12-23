//! Faults are confined to the private installation on the runner's tmpfs.
use super::*;

pub(super) fn preflight(profile: &Profile) {
    let bytes = serde_json::to_vec(profile).unwrap();
    let file = profile.file();
    let old = file.with_extension("prior");
    let writer = file.with_file_name("writer");
    let publisher = file.with_file_name("publisher");
    let pin = profile.pin();
    for program in [Program::Writer, Program::Publisher] {
        assert!(pin.verify_process(program).is_err());
    }
    assert!(Installation::pin(&[]).is_err());
    assert!(Installation::pin(&[1; 2049]).is_err());
    assert!(Installation::pin(b"unrelated").is_err());
    for path in [&file, &writer, &publisher] {
        let mode = fs::metadata(path).unwrap().permissions();
        fs::set_permissions(path, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(Installation::pin(&bytes).is_err());
        fs::set_permissions(path, mode).unwrap();
        fs::hard_link(path, &old).unwrap();
        assert!(Installation::pin(&bytes).is_err());
        fs::remove_file(&old).unwrap();
        fs::rename(path, &old).unwrap();
        std::os::unix::fs::symlink(&old, path).unwrap();
        assert!(Installation::pin(&bytes).is_err());
        fs::rename(&old, path).unwrap();
    }
    // Restoring names and modes cannot renew the superseded job.
    assert!(pin.executable(Program::Writer).is_err());
    profile.pin().check().unwrap();
}

pub(super) async fn cancel_before_job(profile: &Profile) {
    let file = profile.file();
    let old = file.with_extension("prior");
    let installation = profile.pin();
    let (mut worker, mut control) = launch(&installation, Actor::Writer);
    ready(&mut control, profile).await;
    fs::rename(&file, &old).unwrap();
    fs::copy(&old, &file).unwrap();
    assert!(installation.check().is_err());
    // No job frame follows a superseded installation.
    control.shutdown().await.unwrap();
    let status = timeout(Wait::from_secs(5), worker.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.code(), Some(REFUSED));
    fs::rename(old, file).unwrap();
}

// The publisher inspects the completion key twice during collection,
// twice during validation, then once immediately before the conditional PUT.
// Interrupt that read or the response to an accepted write. For a login,
// revoke and restore its mode in place. The directory does not change.
pub(super) async fn interrupt(
    fixture: &Fixture,
    bucket: &Bucket,
    start: &StartManifest,
    case: Case,
    login: Option<ArchiveLogin>,
) {
    let key = copy_done(Store::Ledger, &start.backup_id);
    let path = login.map_or_else(|| fixture.profile.file(), credentials::path);
    let old = path.with_extension("prior");
    let swap = path.clone();
    let mut reads = 0;
    bucket.watch_manifests(move |name, accepted| {
        if name != key {
            return;
        }
        if !accepted {
            reads += 1;
        }
        if (case == Case::BeforePut && !accepted && reads == 5)
            || (case == Case::AfterPut && accepted)
        {
            if login.is_some() {
                for mode in [0o000, 0o400] {
                    fs::set_permissions(&swap, fs::Permissions::from_mode(mode)).unwrap();
                }
            } else {
                fs::rename(&swap, swap.with_extension("prior")).unwrap();
                fs::copy(swap.with_extension("prior"), &swap).unwrap();
            }
        }
    });
    let job = fixture.profile.pin().with_credentials().unwrap();
    assert!(
        timeout(Wait::from_secs(22), Box::pin(fixture.run(start, case)))
            .await
            .unwrap()
    );
    assert!(fixture.profile.registered());
    assert!(job.check().is_err());
    if login.is_none() {
        fs::rename(old, path).unwrap();
    }
    assert!(job.check().is_err());
    fixture.profile.pin().with_credentials().unwrap();
}

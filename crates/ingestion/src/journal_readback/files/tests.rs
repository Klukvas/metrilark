use super::*;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "metrilark-readback-files-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    // macOS /var -> /private/var: test from the resolved real path.
    dir.canonicalize().expect("canonical")
}

#[test]
fn symlink_components_are_refused_and_directories_open() {
    let dir = temp_dir("walk");
    std::fs::create_dir_all(dir.join("base/5")).expect("base");
    symlink(dir.join("base"), dir.join("linked")).expect("symlink");
    assert!(open_directory(&dir.join("base/5")).is_ok());
    let error = open_directory(&dir.join("linked/5")).expect_err("symlink component");
    assert_eq!(error.code, "path_symlink_or_not_directory");
    assert_eq!(
        open_directory(Path::new("relative"))
            .expect_err("relative")
            .code,
        "path_not_absolute"
    );
    assert_eq!(
        open_directory(&dir.join("base/../base"))
            .expect_err("dotdot")
            .code,
        "path_component"
    );
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn observation_distinguishes_absent_regular_and_symlink() {
    let dir = temp_dir("observe");
    std::fs::write(dir.join("1100"), vec![7u8; 8192]).expect("file");
    std::fs::write(dir.join("1101"), b"").expect("empty");
    symlink(dir.join("1100"), dir.join("1102")).expect("symlink");
    std::fs::create_dir(dir.join("1103")).expect("dir");
    let fd = open_directory(&dir).expect("open");
    assert!(matches!(
        observe(&fd, "1100"),
        Ok(Observation::File { size: 8192, .. })
    ));
    assert!(matches!(
        observe(&fd, "1101"),
        Ok(Observation::File {
            size: 0,
            blocks: 0,
            ..
        })
    ));
    assert_eq!(observe(&fd, "1102"), Ok(Observation::NotRegular));
    assert_eq!(observe(&fd, "1103"), Ok(Observation::NotRegular));
    assert_eq!(observe(&fd, "1199"), Ok(Observation::Absent));
    let names = list(&fd, |name| name.starts_with("110")).expect("list");
    assert_eq!(
        names.into_iter().collect::<Vec<_>>(),
        ["1100", "1101", "1102", "1103"]
    );
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn create_once_refuses_an_existing_name_and_a_symlink() {
    let dir = temp_dir("create");
    let fd = open_directory(&dir).expect("open");
    create_once(&fd, "receipt.json", b"{\"a\":1}").expect("first");
    assert_eq!(
        std::fs::read(dir.join("receipt.json")).expect("read"),
        b"{\"a\":1}"
    );
    assert_eq!(
        create_once(&fd, "receipt.json", b"{}")
            .expect_err("second")
            .code,
        "exists"
    );
    symlink(dir.join("elsewhere"), dir.join("link.json")).expect("symlink");
    assert_eq!(
        create_once(&fd, "link.json", b"{}")
            .expect_err("symlink")
            .code,
        "exists"
    );
    assert!(!dir.join("elsewhere").exists());
    assert_eq!(
        read_child(&fd, "receipt.json", 64).expect("read"),
        b"{\"a\":1}"
    );
    assert_eq!(
        read_child(&fd, "receipt.json", 3).expect_err("limit").code,
        "read_too_large"
    );
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

/// A run killed while writing (SIGKILL on the actor timeout) leaves only its
/// temporary file: the final name stays absent, so the retry publishes the
/// whole receipt instead of meeting a truncated one (`receipt_conflict`).
#[test]
fn a_killed_write_leaves_no_receipt_and_the_retry_publishes_it() {
    let dir = temp_dir("partial");
    let fd = open_directory(&dir).expect("open");
    let leftover = dir.join(partial_name("receipt.json", 4_000_001));
    std::fs::write(&leftover, b"{\"trunc").expect("killed run");
    assert_eq!(observe(&fd, "receipt.json"), Ok(Observation::Absent));
    create_once(&fd, "receipt.json", b"{\"a\":1}").expect("retry");
    assert_eq!(
        std::fs::read(dir.join("receipt.json")).expect("read"),
        b"{\"a\":1}"
    );
    let names = list(&fd, |name| name != "." && name != "..").expect("list");
    assert_eq!(names.into_iter().collect::<Vec<_>>(), ["receipt.json"]);
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

/// A temporary file whose receipt was published (its run could not remove
/// it) is swept by the next publication of any name; one of a receipt not
/// published yet belongs to a run that may still link it and stays.
#[test]
fn a_leftover_of_a_published_receipt_is_swept_by_the_next_publication() {
    let dir = temp_dir("leftover");
    let fd = open_directory(&dir).expect("open");
    create_once(&fd, "first.json", b"{\"a\":1}").expect("first");
    let published = partial_name("first.json", 4_000_002);
    let pending = partial_name("third.json", 4_000_003);
    std::fs::write(dir.join(&published), b"{\"a\":1}").expect("leftover");
    std::fs::write(dir.join(&pending), b"{\"c").expect("pending");
    create_once(&fd, "second.json", b"{\"b\":2}").expect("second");
    let mut names: Vec<String> = list(&fd, |name| name != "." && name != "..")
        .expect("list")
        .into_iter()
        .collect();
    names.sort();
    assert_eq!(
        names,
        [pending, "first.json".to_owned(), "second.json".to_owned()]
    );
    assert_eq!(published_name(&partial_name("a.json", 7)), Some("a.json"));
    assert_eq!(published_name(".a.json.partial.x"), None);
    assert_eq!(published_name("a.json"), None);
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

/// Publication never replaces a receipt and leaves no temporary file, also
/// when the name already exists.
#[test]
fn a_refused_publication_leaves_only_the_first_receipt() {
    let dir = temp_dir("refused");
    let fd = open_directory(&dir).expect("open");
    create_once(&fd, "receipt.json", b"{\"a\":1}").expect("first");
    assert_eq!(
        create_once(&fd, "receipt.json", b"{\"b\":2}")
            .expect_err("second")
            .code,
        "exists"
    );
    let names = list(&fd, |name| name != "." && name != "..").expect("list");
    assert_eq!(names.into_iter().collect::<Vec<_>>(), ["receipt.json"]);
    assert_eq!(
        std::fs::read(dir.join("receipt.json")).expect("read"),
        b"{\"a\":1}"
    );
    let mode = std::fs::metadata(dir.join("receipt.json"))
        .expect("stat")
        .permissions();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
        0o400
    );
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

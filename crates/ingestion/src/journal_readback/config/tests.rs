use super::*;
use std::io::Write as _;
use std::os::unix::fs::{PermissionsExt, symlink};

const VALID: &str = "# registered node\npgdata=/var/lib/postgresql/18/docker\nnode_slot=slot_b\n\
node_incarnation=11111111-1111-4111-8111-111111111111\nreceipts_dir=/var/lib/metrilark-readback\n\
socket_dir=/var/run/postgresql\ndatabase=journal_e5\n";

#[test]
fn closed_keys_each_exactly_once() {
    let config = parse(VALID).expect("valid");
    assert_eq!(config.node_slot, NodeSlot::B);
    assert_eq!(
        config.pgdata,
        PathBuf::from("/var/lib/postgresql/18/docker")
    );
    assert_eq!(
        parse(&format!("{VALID}database=x\n")),
        Err(ConfigError("config_duplicate_key"))
    );
    assert_eq!(
        parse(&format!("{VALID}command=/bin/sh\n")),
        Err(ConfigError("config_unknown_key"))
    );
    assert_eq!(
        parse(&VALID.replace("database=journal_e5\n", "")),
        Err(ConfigError("config_missing_key"))
    );
    assert_eq!(
        parse(&VALID.replace("slot_b", "slot_c")),
        Err(ConfigError("config_node_slot"))
    );
    assert_eq!(
        parse(&VALID.replace("journal_e5", "j;drop")),
        Err(ConfigError("config_database"))
    );
}

#[test]
fn paths_reject_dot_dot_relative_and_empty_components() {
    for bad in [
        "/var/lib/../etc",
        "var/lib",
        "/var//lib",
        "/var/lib/",
        "/",
        "/var/./lib",
        "/var/lib/..",
    ] {
        assert_eq!(checked_path(bad), None, "{bad}");
        assert_eq!(
            parse(&VALID.replace("/var/lib/postgresql/18/docker", bad)),
            Err(ConfigError("config_path")),
            "{bad}"
        );
    }
    assert!(checked_path("/var/lib/postgresql/18/docker").is_some());
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "metrilark-readback-config-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    dir
}

#[test]
fn load_checks_owner_mode_regular_and_symlink() {
    let dir = temp_dir("load");
    let file = dir.join("journal-readback.conf");
    std::fs::File::create(&file)
        .expect("create")
        .write_all(VALID.as_bytes())
        .expect("write");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).expect("mode");
    let euid = rustix::process::geteuid().as_raw();
    assert!(load(&file, euid).is_ok());
    assert_eq!(
        load(&file, euid.wrapping_add(1)),
        Err(ConfigError("config_owner"))
    );
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).expect("mode");
    assert_eq!(load(&file, euid), Err(ConfigError("config_mode")));
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).expect("mode");
    let link = dir.join("link.conf");
    symlink(&file, &link).expect("symlink");
    assert_eq!(load(&link, euid), Err(ConfigError("config_open")));
    assert_eq!(load(&dir, euid), Err(ConfigError("config_not_regular")));
    let big = dir.join("big.conf");
    std::fs::write(&big, "#".repeat(5000)).expect("big");
    std::fs::set_permissions(&big, std::fs::Permissions::from_mode(0o600)).expect("mode");
    assert_eq!(load(&big, euid), Err(ConfigError("config_size")));
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[cfg(not(feature = "test-hooks"))]
#[test]
fn release_build_has_only_the_fixed_path() {
    assert_eq!(config_path(), Ok(PathBuf::from(CONFIG_PATH)));
}

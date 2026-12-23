//! 4-08 P3a C at the process boundary: `rejoin` and `failover run` with the
//! journal nodes configured (`METRILARK__NODES__*`) and the dry-run provider.
//! TEST-NET addresses and placeholder keys only; no node is ever reached.

use std::process::{Command, Output};

fn cli(args: &[&str], overrides: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_metrilark"))
        .env_clear()
        .args(args)
        .envs(overrides.iter().copied())
        .output()
        .expect("run CLI process")
}

const REJOIN: [&str; 7] = [
    "rejoin",
    "--slot",
    "a",
    "--operation",
    "00000000-0000-0000-0000-000000000050",
    "--assignment",
    "00000000-0000-0000-0000-000000000041",
];
const INCARNATION_A: &str = "00000000-0000-0000-0000-0000000000a1";
const INCARNATION_B: &str = "00000000-0000-0000-0000-0000000000b1";

/// An operator state directory of placeholders: an `operator-node-key` file
/// (0600, no key material) and the pinned `known_hosts` of both nodes, when
/// asked for. Removed on drop.
struct StateDir(std::path::PathBuf);

impl StateDir {
    fn new(label: &str, with_key: bool) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let path = std::env::temp_dir().join(format!("mlk-p3a-c-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join("known_hosts")).expect("state dir");
        for (slot, incarnation) in [("slot_a", INCARNATION_A), ("slot_b", INCARNATION_B)] {
            let pin = path
                .join("known_hosts")
                .join(format!("{slot}-{incarnation}"));
            std::fs::write(&pin, "placeholder-host ssh-ed25519 placeholder\n").expect("pin");
        }
        if with_key {
            let key = path.join("operator-node-key");
            std::fs::write(&key, "placeholder, not a key\n").expect("key");
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("mode");
        }
        Self(path)
    }

    fn nodes(&self) -> Vec<(&'static str, String)> {
        vec![
            (
                "METRILARK__NODES__STATE_DIR",
                self.0.to_str().expect("utf-8").to_owned(),
            ),
            ("METRILARK__NODES__SLOT_A__ADDRESS", "192.0.2.10".into()),
            (
                "METRILARK__NODES__SLOT_A__INCARNATION",
                INCARNATION_A.into(),
            ),
            ("METRILARK__NODES__SLOT_B__ADDRESS", "192.0.2.11".into()),
            (
                "METRILARK__NODES__SLOT_B__INCARNATION",
                INCARNATION_B.into(),
            ),
        ]
    }

    /// Only what the test itself put there: no provider state, no receipt.
    fn untouched(&self) -> bool {
        std::fs::read_dir(&self.0)
            .expect("state dir")
            .map(|entry| entry.expect("entry").file_name())
            .all(|name| name == "known_hosts" || name == "operator-node-key")
    }
}

impl Drop for StateDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("state dir cleanup failed: {error:?}");
        }
    }
}

fn with(
    base: &[(&'static str, String)],
    extra: &[(&'static str, &str)],
) -> Vec<(&'static str, String)> {
    base.iter()
        .cloned()
        .chain(extra.iter().map(|(key, value)| (*key, (*value).to_owned())))
        .collect()
}

fn run(args: &[&str], env: &[(&'static str, String)]) -> Output {
    let pairs: Vec<(&str, &str)> = env
        .iter()
        .map(|(key, value)| (*key, value.as_str()))
        .collect();
    cli(args, &pairs)
}

/// The rejoin checks the nodes and the pinned keys before its provider, and
/// stops at the D6 preflight; the nodes are never reached (TEST-NET
/// addresses: a spawned ssh would wait its 15 s connect timeout).
#[test]
fn rejoin_checks_nodes_and_keys_then_stops_at_the_preflight() {
    let started = std::time::Instant::now();
    let keyless = StateDir::new("rejoin-keyless", false);
    let dev = [("METRILARK__ENV", "development")];
    for (env, expected) in [
        (with(&keyless.nodes(), &dev), "node_identity_unsafe"),
        (
            with(
                &keyless.nodes(),
                &[
                    ("METRILARK__ENV", "development"),
                    ("METRILARK__NODES__SLOT_B__ADDRESS", "private-canary"),
                ],
            ),
            "nodes_configuration_invalid",
        ),
        (
            with(
                &keyless.nodes(),
                &[
                    ("METRILARK__ENV", "development"),
                    ("METRILARK__NODES__STATE_DIR", "relative/dir"),
                ],
            ),
            "node_state_dir_invalid",
        ),
        (with(&keyless.nodes(), &[]), "node_environment_unset"),
    ] {
        let result = run(&REJOIN, &env);
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert_eq!(result.stderr, format!("{expected}\n").as_bytes());
    }
    let keyed = StateDir::new("rejoin-keyed", true);
    let result = run(&REJOIN, &with(&keyed.nodes(), &dev));
    assert_eq!(result.stderr, b"rejoin_provider_adapter_missing\n");
    assert!(result.stdout.is_empty());
    let dry_run = with(
        &keyed.nodes(),
        &[
            ("METRILARK__ENV", "development"),
            ("METRILARK__FENCING__PROVIDER", "dry-run"),
        ],
    );
    let result = run(&REJOIN, &dry_run);
    if cfg!(feature = "fake-providers") {
        assert_eq!(result.stderr, b"rejoin_basebackup_unavailable\n");
        assert_eq!(
            result.stdout,
            b"rejoin stopped: step=preflight provider=dry-run\n"
        );
    } else {
        // A build without the feature refuses the dry run everywhere.
        assert_eq!(result.stderr, b"fencing_provider_unavailable\n");
        assert!(result.stdout.is_empty());
    }
    assert!(keyed.untouched(), "nothing written");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "no ssh ran"
    );
}

/// With the hosts configured `failover run` stops before its first step on
/// the next missing adapter, the journal hand-off (dry-run build) or the
/// provider, connects to nothing and writes nothing.
#[test]
fn failover_run_with_hosts_configured_stops_before_any_connection() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("address").port().to_string();
    let endpoint = format!("http://127.0.0.1:{port}");
    let state = StateDir::new("failover-hosts", true);
    let logins = [
        ("METRILARK__FAILOVER_DB__HOST", "127.0.0.1"),
        ("METRILARK__FAILOVER_DB__PORT", port.as_str()),
        ("METRILARK__FAILOVER_DB__PASSWORD", "private-canary"),
        ("METRILARK__JOURNAL_FAILOVER_DB__HOST", "127.0.0.1"),
        ("METRILARK__JOURNAL_FAILOVER_DB__PORT", port.as_str()),
        ("METRILARK__JOURNAL_FAILOVER_DB__PASSWORD", "private-canary"),
        ("METRILARK__LIFECYCLE_COPY__ENDPOINT", endpoint.as_str()),
        ("METRILARK__LIFECYCLE_COPY__BUCKET", "lifecycle"),
        ("METRILARK__LIFECYCLE_COPY__REGION", "garage"),
        ("METRILARK__ENV", "development"),
        (
            "METRILARK__LIFECYCLE_COPY__ACCESS_KEY_ID__VALUE",
            "private-canary",
        ),
        (
            "METRILARK__LIFECYCLE_COPY__SECRET_ACCESS_KEY__VALUE",
            "private-canary",
        ),
    ];
    let args = [
        "failover",
        "run",
        "--operation",
        "00000000-0000-0000-0000-000000000007",
        "--started-at",
        "2026-12-18T00:00:00Z",
        "--reason",
        "drill",
    ];
    let without_provider = run(&args, &with(&state.nodes(), &logins));
    assert_eq!(
        without_provider.stderr,
        b"failover_provider_adapter_missing\n"
    );
    assert_eq!(without_provider.stdout, b"failover stopped: step=pre\n");
    let dry_run = with(
        &state.nodes(),
        &[
            logins.as_slice(),
            &[("METRILARK__FENCING__PROVIDER", "dry-run")],
        ]
        .concat(),
    );
    let result = run(&args, &dry_run);
    if cfg!(feature = "fake-providers") {
        assert_eq!(result.stderr, b"journal_handoff_adapter_missing\n");
        assert_eq!(
            result.stdout,
            b"failover stopped: step=pre provider=dry-run\n"
        );
    } else {
        assert_eq!(result.stderr, b"fencing_provider_unavailable\n");
        assert!(result.stdout.is_empty());
    }
    // F7: refused at `journal.ready`, so nothing may exist on disk.
    assert!(state.untouched(), "nothing written before the refusal");
    for output in [&without_provider, &result] {
        assert!(!String::from_utf8_lossy(&output.stdout).contains("private-"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-"));
    }
    match listener.accept() {
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock),
        Ok((_, peer)) => panic!("failover run connected from {peer}"),
    }
}

//! Product-created tenants for the real Rust-through-Caddy contract.
//! Run only with the disposable databases of scripts/ci/caddy_contract.py.
// The fixture is shared with real_path; this target only seeds tenants.
#[allow(dead_code)]
#[path = "../real_path/fixture.rs"]
mod fixture;

use serde_json::json;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the disposable databases of scripts/ci/caddy_contract.py"]
async fn seed_tenants_for_the_caddy_contract() {
    let destination = fixture::env("METRILARK_EDGE_TENANTS_FILE");
    // Refuse an existing path (including symlinks), and restrict permissions
    // before any key bytes are written. The caller owns this fixture file.
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(destination)
        .expect("create owner-only edge tenant file");
    let normal = fixture::Tenant::new().await;
    let paused = fixture::Tenant::new().await;
    paused.pause().await;
    let deleting = fixture::Tenant::new().await;
    deleting.request_deletion().await;
    let mut tenants = json!({
        "normal": {"public_id": normal.public_id, "backend_secret": normal.backend_secret},
        "paused": {"public_id": paused.public_id, "backend_secret": paused.backend_secret},
        "deleting": {"public_id": deleting.public_id, "backend_secret": deleting.backend_secret},
    });
    if std::env::var("METRILARK_EDGE_BODY_TENANTS").as_deref() == Ok("1") {
        for index in 0..10 {
            // Tenant::new creates a fresh organization through product APIs.
            let tenant = fixture::Tenant::new().await;
            tenants[format!("body_{index}")] = json!({
                "public_id": tenant.public_id,
                "backend_secret": tenant.backend_secret,
            });
        }
    }
    // Keys go only to the private file, never the test harness's stdout.
    serde_json::to_writer(&mut output, &tenants).expect("write edge tenant file");
    output.flush().expect("flush edge tenant file");
}

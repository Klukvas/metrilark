//! SIGTERM right after `Shutdown::install` returns, before the runtime has
//! polled anything, is a requested shutdown and not the default action.
//!
//! A test binary of its own: once registered, the handler stays for the
//! whole process.

#![cfg(unix)]

use std::process::Command;
use std::time::Duration;

use metrilark_core::shutdown::Shutdown;

#[tokio::test(flavor = "current_thread")]
async fn sigterm_before_the_listener_task_runs_requests_shutdown() {
    // On one thread the spawned listener task cannot run before the await
    // below, so only handlers registered by `install` itself can catch this.
    let shutdown = Shutdown::install();
    let status = Command::new("kill")
        .args(["-TERM", &std::process::id().to_string()])
        .status()
        .expect("run kill");
    assert!(status.success(), "kill -TERM failed");
    tokio::time::timeout(Duration::from_secs(10), shutdown.requested())
        .await
        .expect("SIGTERM requests shutdown");
}

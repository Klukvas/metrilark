use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

pub(super) struct Workspace(pub(super) PathBuf);
impl Workspace {
    pub(super) fn new() -> Self {
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target"));
        let path = target.join(format!(
            "tracing-lint-fixture-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).expect("new fixture directory");
        let fixture = Self(path);
        fixture.write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/core\"]\nresolver = \"3\"\n",
        );
        fixture.write(
            "Cargo.lock",
            "version = 4\n[[package]]\nname = \"fixture-core\"\nversion = \"0.0.0\"\n",
        );
        fixture.write(
            "crates/core/Cargo.toml",
            "[package]\nname = \"fixture-core\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        );
        fixture.write(
            "crates/core/src/lib.rs",
            "pub fn start() { tracing::info!(\"safe\"); }\n",
        );
        fixture.write(
            "crates/core/src/telemetry/catalog.rs",
            "pub const MESSAGES: &[&str] = &[\"safe\"];\n",
        );
        fixture
    }
    pub(super) fn write(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        std::fs::write(path, text).expect("fixture source");
    }
    pub(super) fn audit(&self) -> std::process::Output {
        std::process::Command::new(env!("CARGO_BIN_EXE_metrilark-tracing-lint"))
            .arg(&self.0)
            .output()
            .expect("real CLI")
    }

    pub(super) fn audit_bounded(&self) -> std::process::Output {
        // A future resolver regression cannot hang the runner after a future regression. This applies only to this owned child process.
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_metrilark-tracing-lint"))
            .arg(&self.0)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("bounded child");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if child.try_wait().expect("wait").is_some() {
                return child.wait_with_output().expect("output");
            }
            if std::time::Instant::now() >= deadline {
                child.kill().expect("kill only owned child");
                let _ = child.wait();
                panic!("resolver exceeded bounded child deadline");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).expect("remove only this newly-created fixture");
    }
}

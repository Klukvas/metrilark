//! The gauges of [`super::gauges`] as a node_exporter textfile (4-08 S5b).
//!
//! In production the guard has `network_mode: none`, so nothing can scrape
//! its loopback `/metrics`. It writes the same four gauges, in Prometheus
//! text format, to one `*.prom` file in a host directory that node_exporter's
//! textfile collector reads (write to a temp file in the same directory,
//! fsync, atomic rename: the collector never sees a half-written file).
//!
//! Two guards run per node; node_exporter refuses two series with one name
//! and one label set, so every series carries the guard's `slot`.
use super::gauges;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The slots one node runs a guard for.
pub const SLOTS: [&str; 2] = ["a", "b"];

/// node_exporter reads files with this suffix only, so the temp file (same
/// name plus [`TEMP_SUFFIX`]) is never picked up half-written.
pub const FILE_SUFFIX: &str = ".prom";
const TEMP_SUFFIX: &str = ".tmp";
/// node_exporter runs under another uid and the guard's umask is 077.
const FILE_MODE: u32 = 0o644;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Textfile {
    path: PathBuf,
    slot: &'static str,
}

/// Why a textfile target is refused at start-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidTarget;

impl Textfile {
    /// `path`: absolute, a plain `*.prom` file name; `slot`: one of [`SLOTS`].
    pub fn new(path: PathBuf, slot: &str) -> Result<Self, InvalidTarget> {
        let slot = SLOTS
            .into_iter()
            .find(|known| *known == slot)
            .ok_or(InvalidTarget)?;
        let plain_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(FILE_SUFFIX) && !name.starts_with('.'));
        if !path.is_absolute() || !plain_name {
            return Err(InvalidTarget);
        }
        Ok(Self { path, slot })
    }

    /// Publishes the current gauges. Blocking (fsync): run it off the loop.
    pub fn publish(&self) -> std::io::Result<()> {
        write_atomically(&self.path, &render(self.slot, gauges::snapshot()))
    }
}

/// Prometheus text format of `values` (in [`gauges::ALL`] order); the HELP
/// and TYPE lines are identical for every slot.
pub fn render(slot: &str, values: [f64; 4]) -> String {
    let mut text = String::new();
    for ((name, help), value) in gauges::ALL.iter().zip(gauges::HELP).zip(values) {
        text.push_str(&format!(
            "# HELP {name} {help}\n# TYPE {name} gauge\n{name}{{slot=\"{slot}\"}} {value}\n"
        ));
    }
    text
}

fn write_atomically(path: &Path, content: &str) -> std::io::Result<()> {
    let mut temp = path.as_os_str().to_owned();
    temp.push(TEMP_SUFFIX);
    let temp = PathBuf::from(temp);
    let written = write_synced(&temp, content).and_then(|()| fs::rename(&temp, path));
    if written.is_err() {
        // Best effort: the original error is what the caller reports.
        let _ = fs::remove_file(&temp);
    }
    written
}

fn write_synced(path: &Path, content: &str) -> std::io::Result<()> {
    let mut file: File = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(FILE_MODE)
        .open(path)?;
    // An existing temp file keeps its mode, and the umask trims a new one.
    file.set_permissions(fs::Permissions::from_mode(FILE_MODE))?;
    file.write_all(content.as_bytes())?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("guard-textfile-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).expect("scratch directory");
        dir
    }

    #[test]
    fn names_and_types_equal_the_http_metrics() {
        let text = render("a", [1.0, 2.0, 0.0, 0.0]);
        let typed: Vec<(&str, &str)> = text
            .lines()
            .filter_map(|line| line.strip_prefix("# TYPE ")?.split_once(' '))
            .collect();
        let expected: Vec<(&str, &str)> = gauges::ALL.iter().map(|name| (*name, "gauge")).collect();
        assert_eq!(typed, expected);
        // Every sample belongs to a declared name and carries the slot.
        for line in text.lines().filter(|line| !line.starts_with('#')) {
            let name = line.split('{').next().expect("name");
            assert!(gauges::ALL.contains(&name), "{line}");
            assert!(line.contains("{slot=\"a\"} "), "{line}");
        }
    }

    #[test]
    fn help_and_type_lines_do_not_depend_on_the_slot() {
        let comments = |slot| {
            render(slot, [0.0; 4])
                .lines()
                .filter(|line| line.starts_with('#'))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(comments("a"), comments("b"));
    }

    #[test]
    fn targets_are_absolute_plain_prom_files_of_a_known_slot() {
        let ok = |path: &str, slot| Textfile::new(PathBuf::from(path), slot);
        assert!(ok("/t/journal_guard_a.prom", "a").is_ok());
        for (path, slot) in [
            ("t/journal_guard_a.prom", "a"),
            ("/t/journal_guard_a.txt", "a"),
            ("/t/.hidden.prom", "a"),
            ("/t/", "a"),
            ("/t/journal_guard_a.prom", "c"),
            ("/t/journal_guard_a.prom", ""),
        ] {
            assert_eq!(ok(path, slot), Err(InvalidTarget), "{path} {slot}");
        }
    }

    #[test]
    fn publish_replaces_the_file_atomically_and_leaves_no_temp_file() {
        let dir = scratch("publish");
        let target = dir.join("journal_guard_a.prom");
        fs::write(&target, "old").expect("old file");
        let textfile = Textfile::new(target.clone(), "a").expect("target");
        textfile.publish().expect("publish");
        let text = fs::read_to_string(&target).expect("file");
        assert!(
            text.contains("# TYPE journal_guard_degraded gauge"),
            "{text}"
        );
        let mode = fs::metadata(&target)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, FILE_MODE);
        let names: Vec<_> = fs::read_dir(&dir)
            .expect("directory")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(names, ["journal_guard_a.prom"]);
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_missing_directory_is_an_error_not_a_panic() {
        let dir = scratch("missing");
        let target = dir.join("absent").join("journal_guard_b.prom");
        let textfile = Textfile::new(target, "b").expect("target");
        assert!(textfile.publish().is_err());
        fs::remove_dir_all(dir).expect("cleanup");
    }
}

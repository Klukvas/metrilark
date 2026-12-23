//! Free space of the PGDATA volume for the `guard_disk` heartbeat (ADR-0001 §9).
use std::path::Path;

/// Bytes available to an unprivileged writer on the volume of `path`
/// (`statvfs`: `f_bavail × f_frsize`), clamped to the `bigint` column.
pub fn free_bytes(path: &Path) -> std::io::Result<i64> {
    let stat = rustix::fs::statvfs(path)?;
    let free = u128::from(stat.f_bavail) * u128::from(stat.f_frsize);
    Ok(i64::try_from(free).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::free_bytes;

    #[test]
    fn statvfs_reports_the_volume_of_an_existing_path() {
        let free = free_bytes(&std::env::temp_dir()).expect("statvfs");
        assert!(free >= 0);
        assert!(free_bytes(std::path::Path::new("/nonexistent/metrilark-guard")).is_err());
    }
}

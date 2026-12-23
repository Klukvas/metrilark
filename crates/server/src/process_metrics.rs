//! Process gauges of the standard Prometheus names, read from `/proc/self`
//! (4-08 D-8: no extra crate). Only Linux has them; elsewhere [`publish`]
//! does nothing, so a macOS dev run has no such series.

/// Resident set size, bytes.
pub const RESIDENT_MEMORY: &str = "process_resident_memory_bytes";
/// Open file descriptors.
pub const OPEN_FDS: &str = "process_open_fds";
/// Soft limit of open files.
pub const MAX_FDS: &str = "process_max_fds";

/// Refreshes the three gauges. Where `/proc/self` does not exist (macOS) no
/// file can be read and nothing is published; a value that cannot be read
/// keeps its last one.
pub fn publish() {
    if let Some(bytes) = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| parse_resident_bytes(&status))
    {
        metrics::gauge!(RESIDENT_MEMORY).set(bytes as f64);
    }
    if let Some(count) = open_fds() {
        metrics::gauge!(OPEN_FDS).set(count as f64);
    }
    if let Some(max) = std::fs::read_to_string("/proc/self/limits")
        .ok()
        .and_then(|limits| parse_max_open_files(&limits))
    {
        metrics::gauge!(MAX_FDS).set(max as f64);
    }
}

/// Entries of `/proc/self/fd`, less the descriptor the listing itself holds.
fn open_fds() -> Option<usize> {
    let entries = std::fs::read_dir("/proc/self/fd").ok()?.count();
    Some(entries.saturating_sub(1))
}

/// `VmRSS:   12345 kB` of `/proc/self/status`, in bytes.
fn parse_resident_bytes(status: &str) -> Option<u64> {
    let line = status.lines().find_map(|l| l.strip_prefix("VmRSS:"))?;
    let mut parts = line.split_whitespace();
    let kib: u64 = parts.next()?.parse().ok()?;
    (parts.next()? == "kB").then(|| kib.saturating_mul(1024))
}

/// The soft `Max open files` limit of `/proc/self/limits`; `unlimited` has no
/// number to publish.
fn parse_max_open_files(limits: &str) -> Option<u64> {
    let line = limits
        .lines()
        .find_map(|l| l.strip_prefix("Max open files"))?;
    line.split_whitespace().next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::{parse_max_open_files, parse_resident_bytes};

    #[test]
    fn resident_memory_is_read_in_bytes() {
        let status = "Name:\tworker\nVmRSS:\t   2048 kB\nThreads:\t4\n";
        assert_eq!(parse_resident_bytes(status), Some(2048 * 1024));
    }

    #[test]
    fn resident_memory_without_the_line_or_unit_is_none() {
        assert_eq!(parse_resident_bytes("Name:\tworker\n"), None);
        assert_eq!(parse_resident_bytes("VmRSS:\t12 MB\n"), None);
    }

    #[test]
    fn max_open_files_is_the_soft_limit() {
        let limits = "Limit      Soft Limit   Hard Limit   Units\n\
                      Max open files            1024                 524288               files     \n";
        assert_eq!(parse_max_open_files(limits), Some(1024));
    }

    #[test]
    fn unlimited_open_files_publishes_nothing() {
        let limits = "Max open files            unlimited            unlimited            files\n";
        assert_eq!(parse_max_open_files(limits), None);
    }
}

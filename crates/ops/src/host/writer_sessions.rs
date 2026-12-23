//! Count the reserve's SQL writers through a new local journal_guard session.
//! A connection or evidence failure never stands in for a drained node.

use std::fs;
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::os::unix::fs::{DirBuilderExt as _, symlink};
use std::path::{Path, PathBuf};

use sqlx::Error;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use uuid::Uuid;

use super::HostError;
use super::node::Node;
use crate::fencing::node_step::NodeStep;

const SOCKET: &str = ".s.PGSQL.5432";

/// SQLx requires a directory containing a socket with a fixed basename.
/// Put the alias in root's private state, never in the slot account's
/// directory. The descriptor pins the socket inode through connect even
/// when its original name is replaced with a link to a different cluster.
struct SocketAlias {
    dir: PathBuf,
    socket: OwnedFd,
}

impl SocketAlias {
    fn new(node: &Node) -> Result<Self, HostError> {
        let socket = node.pin_socket(SOCKET)?;
        let dir = node.state_dir.join(Uuid::new_v4().simple().to_string());
        let unavailable = HostError::Retry("journal_socket_alias_unavailable");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|_| unavailable)?;
        let alias = Self { dir, socket };
        let target = format!("/proc/self/fd/{}", alias.socket.as_raw_fd());
        symlink(target, alias.dir.join(SOCKET)).map_err(|_| unavailable)?;
        Ok(alias)
    }
}

impl Drop for SocketAlias {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.dir.join(SOCKET));
        let _ = fs::remove_dir(&self.dir);
    }
}

fn options(dir: &Path) -> Result<PgConnectOptions, HostError> {
    // Only the local trust rule. No credential lookup, ambient PGOPTIONS,
    // SSL certificate reads or TCP fallback on an unavailable socket.
    let options = PgConnectOptions::new_without_pgpass()
        .socket(dir)
        .port(5432)
        .username("journal_guard")
        .database("metrilark_journal")
        .application_name("metrilark-host-drain")
        .ssl_mode(
            "disable"
                .parse()
                .map_err(|_| HostError::Fault("journal_socket_ssl"))?,
        )
        .password("");
    if options.get_options().is_some() {
        return Err(HostError::Refused("journal_options_untrusted"));
    }
    Ok(options)
}

fn database_error(error: Error) -> HostError {
    match error {
        Error::Io(_) | Error::PoolTimedOut => HostError::Retry("journal_connection_unavailable"),
        Error::Database(ref cause)
            if matches!(
                cause.code().as_deref(),
                Some("57P01" | "57P02" | "57P03" | "53300" | "57014")
            ) =>
        {
            HostError::Retry("journal_connection_unavailable")
        }
        _ => HostError::Refused("writer_sessions_unreadable"),
    }
}

fn decimal(count: i64) -> Result<String, HostError> {
    u32::try_from(count)
        .map(|value| value.to_string())
        .map_err(|_| HostError::Refused("writer_sessions_unreadable"))
}

pub fn count(node: &Node) -> Result<String, HostError> {
    let _change = node.changing_slot()?;
    let budget = NodeStep::WriterSessions
        .deadline()
        .saturating_sub(super::COMPOSE_MARGIN);
    super::runtime()?.block_on(async {
        let (_, count) = tokio::time::timeout(budget, count_locked(node))
            .await
            .map_err(|_| HostError::Retry("writer_sessions_timeout"))??;
        decimal(count)
    })
}

/// One autocommit query in a fresh pool. Keep the socket pinned until
/// the observer has disconnected. The caller holds the slot change lock.
pub(super) async fn count_locked(node: &Node) -> Result<(bool, i64), HostError> {
    let socket = SocketAlias::new(node)?;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .min_connections(0)
        .connect_lazy_with(options(&socket.dir)?);
    let count = metrilark_ingestion::journal_guard::writer_sessions(&pool).await;
    pool.close().await;
    count.map_err(database_error)
}

pub(super) async fn observe_locked(
    node: &Node,
) -> Result<metrilark_ingestion::journal_guard::RecoveryObservation, HostError> {
    let socket = SocketAlias::new(node)?;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .min_connections(0)
        .connect_lazy_with(options(&socket.dir)?);
    let observation = metrilark_ingestion::journal_guard::recovery_observation(&pool).await;
    pool.close().await;
    observation.map_err(database_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_readable_count_in_the_wire_range_can_prove_drain() {
        assert_eq!(decimal(0).as_deref(), Ok("0"));
        assert_eq!(decimal(12).as_deref(), Ok("12"));
        let refused = HostError::Refused("writer_sessions_unreadable");
        assert_eq!(decimal(-1), Err(refused));
        assert_eq!(decimal(i64::from(u32::MAX) + 1), Err(refused));
        assert_eq!(database_error(Error::RowNotFound), refused);
        assert_eq!(
            database_error(Error::PoolTimedOut),
            HostError::Retry("journal_connection_unavailable")
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn connect_uses_the_pinned_socket_even_after_replacement() {
        use crate::fencing::fake::Scratch;
        use std::os::unix::net::{UnixListener, UnixStream};

        let scratch = Scratch::new("host-pin");
        let node = super::super::tests::node(&scratch, "journal-a\n").expect("node");
        fs::create_dir(node.socket_dir()).expect("run");
        let path = node.socket_dir().join(SOCKET);
        let original = UnixListener::bind(&path).expect("bind");
        original.set_nonblocking(true).expect("nonblocking");
        let alias = SocketAlias::new(&node).expect("alias");
        fs::rename(&path, node.socket_dir().join("old")).expect("rename");
        let replacement = UnixListener::bind(path).expect("replace");
        replacement.set_nonblocking(true).expect("nonblocking");
        let _client = UnixStream::connect(alias.dir.join(SOCKET)).expect("connect");
        original.accept().expect("original socket");
        assert!(replacement.accept().is_err());
        let temporary = alias.dir.clone();
        drop(alias);
        assert!(!temporary.exists());
    }
}

//! Zombie INSERTs (ADR-0007 п. 5): the leader lock and the cursor CAS do not
//! stop an INSERT already sent to ClickHouse, which can land after the
//! mutation with a higher block number. Before a mutation the job waits at
//! least twice the worker's `receive_timeout` from the ack, on ClickHouse's
//! clock, then kills any INSERT of `worker` started before the ack and checks
//! again. `system.processes` of 26.8 has no start time: it is `now - elapsed`. An INSERT sent after the check is caught by verifying (S17).
use super::client::{MaintClient, MaintError};
use crate::batch::CH_TIMEOUT;
use chrono::{DateTime, Utc};
use std::time::Duration;

/// Twice the `worker` profile's `receive_timeout` (60 s, ADR-0006 §11).
pub const ZOMBIE_WAIT: Duration = Duration::from_secs(2 * CH_TIMEOUT.as_secs());

/// The login whose INSERTs may outlive their client (users.xml).
const WORKER_USER: &str = "worker";
/// `system.processes.query_kind` of an INSERT.
const INSERT_KIND: &str = "Insert";

const ZOMBIE_INSERTS: &str = include_str!("zombie_inserts.ch.sql");
const KILL_QUERY: &str = include_str!("kill_query.ch.sql");

/// What one check found; the caller repeats until [`ZombieStep::Clear`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZombieStep {
    /// Too early: this much of the wait is left.
    Wait(Duration),
    /// This many old INSERTs were killed; check again.
    Killed(usize),
    /// No INSERT of `worker` started before the ack is running.
    Clear,
}

/// One check against `ack`, taken earlier with [`MaintClient::now`]. `wait`
/// is [`ZOMBIE_WAIT`] in production; tests pass a shorter one.
pub async fn zombie_step(
    client: &MaintClient,
    ack: DateTime<Utc>,
    wait: Duration,
) -> Result<ZombieStep, MaintError> {
    let elapsed = (client.now().await? - ack).to_std().unwrap_or_default();
    if elapsed < wait {
        return Ok(ZombieStep::Wait(wait - elapsed));
    }
    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Row {
        query_id: String,
    }
    let old = client
        .ch()
        .query(ZOMBIE_INSERTS)
        .param("user", WORKER_USER)
        .param("kind", INSERT_KIND)
        .param("ack_ms", ack.timestamp_millis())
        .fetch_all::<Row>()
        .await?;
    if old.is_empty() {
        return Ok(ZombieStep::Clear);
    }
    for row in &old {
        client
            .ch()
            .query(KILL_QUERY)
            .param("id", row.query_id.as_str())
            .execute()
            .await?;
    }
    Ok(ZombieStep::Killed(old.len()))
}

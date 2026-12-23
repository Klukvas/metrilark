//! The `maint` login (settings section `clickhouse_maint`) and the two values
//! only ClickHouse may compute: its own clock and the hash of a key name.
use chrono::{DateTime, Utc};
use clickhouse::Client;

/// The only ClickHouse user that may run deletion mutations (users.xml).
pub const MAINT_USER: &str = "maint";

const NOW: &str = include_str!("now.ch.sql");
const CURRENT_USER: &str = include_str!("current_user.ch.sql");
const KEY_HASH: &str = include_str!("key_hash.ch.sql");

/// Stable codes only: a ClickHouse error text can carry the mutation command.
#[derive(Debug, thiserror::Error)]
pub enum MaintError {
    #[error("maint_clickhouse")]
    ClickHouse(#[from] clickhouse::error::Error),
    /// The client is logged in as someone else than `maint`.
    #[error("maint_wrong_user")]
    WrongUser,
    /// An ALTER left no new mutation, or more than one, on its table.
    #[error("maint_mutation_not_identified")]
    MutationNotIdentified,
    #[error("maint_clock_invalid")]
    ClockInvalid,
    /// ClickHouse answered a value outside its type (an id, a table name).
    #[error("maint_unexpected_value")]
    UnexpectedValue,
}

impl MaintError {
    pub fn code(&self) -> &'static str {
        match self {
            MaintError::ClickHouse(_) => "maint_clickhouse",
            MaintError::WrongUser => "maint_wrong_user",
            MaintError::MutationNotIdentified => "maint_mutation_not_identified",
            MaintError::ClockInvalid => "maint_clock_invalid",
            MaintError::UnexpectedValue => "maint_unexpected_value",
        }
    }
}

/// A ClickHouse client logged in as `maint`; build it from `clickhouse_maint`.
#[derive(Clone)]
pub struct MaintClient {
    ch: Client,
}

impl std::fmt::Debug for MaintClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The client holds the password; never print it.
        f.debug_struct("MaintClient").finish_non_exhaustive()
    }
}

impl MaintClient {
    pub fn new(ch: Client) -> Self {
        Self { ch }
    }

    pub(crate) fn ch(&self) -> &Client {
        &self.ch
    }

    /// Refuses any login but `maint`: mutations under `worker` would pass the
    /// grants check of raw writes and hide a misconfiguration.
    pub async fn ensure_maint(&self) -> Result<(), MaintError> {
        #[derive(clickhouse::Row, serde::Deserialize)]
        struct Row {
            user: String,
        }
        let row = self.ch.query(CURRENT_USER).fetch_one::<Row>().await?;
        if row.user == MAINT_USER {
            Ok(())
        } else {
            Err(MaintError::WrongUser)
        }
    }

    /// ClickHouse's own clock, in milliseconds. The ack moment and the zombie cutoff are taken
    /// on it only: control-plane and ClickHouse clocks are never compared
    /// (ADR-0007 п. 5).
    pub async fn now(&self) -> Result<DateTime<Utc>, MaintError> {
        #[derive(clickhouse::Row, serde::Deserialize)]
        struct Row {
            now_ms: i64,
        }
        let row = self.ch.query(NOW).fetch_one::<Row>().await?;
        DateTime::from_timestamp_millis(row.now_ms).ok_or(MaintError::ClockInvalid)
    }

    /// `cityHash64` of a property key name, by ClickHouse itself so the
    /// mutation matches exactly. The name travels as a query parameter of a
    /// read (query_log lives ≤ 8 days, gate m-08) and never in mutation text,
    /// which `system.mutations` and backups keep (К-32).
    pub async fn key_hash(&self, name: &str) -> Result<u64, MaintError> {
        #[derive(clickhouse::Row, serde::Deserialize)]
        struct Row {
            hash: u64,
        }
        let row = self
            .ch
            .query(KEY_HASH)
            .param("key", name)
            .fetch_one::<Row>()
            .await?;
        Ok(row.hash)
    }
}

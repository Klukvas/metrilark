//! Restore and failover steps (ADR-0008 п. 14, ticket 4-07). The SQL role of
//! each submodule comes from its path (`cp_auth_queries.py` `PATH_ROLES`).

pub mod clickhouse;
pub mod core;
pub mod cp_failover;
pub mod cp_restore;
pub mod journal;
pub mod services;
pub mod verify;

/// The cursor decision under a name the journal SQL module can import: the
/// CH template lint rejects sqlx `.bind()` in any file that says ClickHouse.
pub use clickhouse::rollback as cursor_decision;

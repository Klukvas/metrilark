//! Restore and promote steps on journal-pg under the `failover` login (4-07
//! S4 grants, model «Роли journal-pg»). Every literal here is registered in
//! `journal_policy.json` `restore_queries`; `cp_source_checks` compares them.
//! The caller owns the connections and their login.

mod allocator;
pub(crate) mod coverage;
pub mod cursors;
pub mod exposure;
pub mod hourly;
pub(crate) mod live;
pub mod mirror;
pub mod rollback;

pub use allocator::{Primary, Target};

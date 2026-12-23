//! 3-07 S1: the golden end-to-end harness.
//!
//! Compiled only into the `api` test build with `test-hooks`
//! (`crates/api/src/main.rs`): the query API is a binary crate, and the
//! report, worker and salt clocks are in-process hooks. `run.py` provides the
//! databases, ClickHouse and the frozen journal clock, then runs
//! `chain::golden_cases_through_the_real_chain`.
mod case;
mod chain;
mod collection;
mod compat;
mod control;
mod estimate;
mod faults;
mod faults_runtime;
mod faults_runtime_scope;
mod faults_runtime_version;
mod journal;
mod offline;
mod property;
mod replay;
mod report;
mod stand;
mod usage;
mod warehouse;
mod wire;

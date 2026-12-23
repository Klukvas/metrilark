//! The ClickHouse side of deletion under `maint` (4-06 S16; ADR-0006 §9,
//! ADR-0007 п. 5, 8): the client and its clock, the wait for the worker's
//! zombie INSERTs, and the mutation primitives; the queue with its windows,
//! property keys and trial retention (S17), and the purge step that feeds it.
//! The worker registers them (S21).
pub mod client;
pub mod keys;
pub mod mutation;
pub mod partitions;
pub mod plan;
pub mod queue;
pub mod retention;
pub mod step;
pub mod window;
pub mod zombie;

pub use client::{MaintClient, MaintError};

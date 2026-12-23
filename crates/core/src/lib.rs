//! Building blocks shared by every Metrilark process.
//!
//! This crate stays free of HTTP and storage clients (ADR-0009): those live in
//! `metrilark-server` and `metrilark-storage`, so domain crates never depend on
//! pre-1.0 frameworks directly.

pub mod config;
pub mod deploy;
#[cfg(feature = "fake-providers")]
pub mod fake_providers;
pub mod health;
pub mod secret;
pub mod shutdown;
pub mod telemetry;
#[cfg(feature = "test-hooks")]
pub mod test_hooks;

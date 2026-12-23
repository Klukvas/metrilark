//! The production [`SeedSink`](super::SeedSink): a one-shot local actor
//! (metering «One-shot trusted sink, OS boundary»; 4-07 S15).
//!
//! * The trusted launcher starts `metrilark-seed-sink <operation_id>
//!   <dataset_id> <activation_id> <producer_pid>` under its own fixed service
//!   UID; its stdin is one end of a Unix socket pair, the producer keeps the
//!   other. Nothing else crosses: no path, file name or command argument.
//! * The actor accepts only that kernel peer: PID and UID from the socket
//!   (`SO_PEERCRED` / `LOCAL_PEERPID`), the exact operation challenge, and a
//!   UID different from its own. One session, then it exits.
//! * On a deployed node (4-08 S19a) the slot's socket unit starts
//!   `metrilark-seed-sink --config /etc/metrilark/slot_<x>/seed-sink.conf`
//!   per connection under the slot's service UID (`actor_socket`). The worker
//!   runs in a container whose pids are not the host's, so there the actor
//!   binds the peer by UID only, plus the exact `Hello`; the socket is 0660
//!   to the worker group and mounted into the worker only (decision
//!   2026-12-17, infra-policy `actor-sockets`).
//! * Only the actor picks `<root>/<dataset>/<operation>/<kind>`: create-once
//!   reservation, temporary file, fsync, no-replace publication, directory
//!   fsync, full readback, then the receipt. Caps: 256 MiB a file, 1 GiB the
//!   store, 8 MiB a frame, 2 GiB free space left.
pub mod certified;
mod client;
mod config;
pub mod confirmation;
pub mod gap;
pub mod launch;
mod server;
mod store;
pub mod verification;
mod wire;

pub use client::{ActorSink, Launcher};
pub use config::{
    CONFIG_PATH, ConfigError, MIN_FREE_BYTES, SinkConfig, load as load_config,
    parse as parse_config,
};
pub use server::{Expected, SESSION_LIMIT, main_entry, serve_socket};
pub use store::{SeedStore, StoreHold};

/// Fixed installation path of the actor.
pub const ACTOR_PROGRAM: &str = "/usr/local/libexec/metrilark/metrilark-seed-sink";

#[cfg(test)]
mod tests;

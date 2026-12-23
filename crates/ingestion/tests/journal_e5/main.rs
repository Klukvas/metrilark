//! E5 (2-01 S5) on the real two-node journal fixture: the key partition
//! lifecycle (journal_maint LOGIN) and the product readback with the native
//! actor running inside both PostgreSQL 18.6 containers under the PGDATA
//! owner, plus the inventory-only SQL witness.
//!
//! Run only by `scripts/ci/journal_e5.py`, which builds the Linux actor,
//! installs it with the node configuration and receipts directories, owns
//! the containers and checks the exact test list and pass count. Every test
//! is `#[ignore]`; tests share the cluster and pause/stop the standby: one
//! thread. Fixture pairs are of past hours (due without waiting W); their due
//! is anchored at creation for the dispatch/privacy evaluation (explicit model
//! shift, `test-hooks` only). Round budgets are scaled only where a test says
//! so (`LifecycleTimings::scaled`, receipts record `timings: scaled:<permille>`).
mod budget;
mod canary;
mod crash;
mod detach_forward;
mod drain;
mod incident;
mod kid;
mod negatives;
mod pairs;
mod partitions;
mod pass_guards;
mod pass_start_due;
mod readback;
mod rights;
mod round_error;
mod rounds;
mod schedule;
mod standby;
mod standby_wait;
mod support;
mod watch;
mod yield_to_due;

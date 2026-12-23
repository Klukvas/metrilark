//! E3 (2-01 S3) on the real two-node journal fixture: primary + synchronous
//! physical standby (PostgreSQL 18.6), migrated by `metrilark migrate-journal`.
//!
//! Run only by `scripts/ci/journal_e3.py`, which owns the containers, applies
//! the migrations, bootstraps e1, creates the fixture leaves as `journal_maint`,
//! checks the exact test list and the non-zero pass count. Every test is
//! `#[ignore]` and needs the fixture environment; none is skipped silently.
//! Tests share the cluster and stop/pause the standby: run with one thread.
mod acl;
mod barrier;
mod deadlines;
mod discard;
mod epoch;
mod metrics;
mod partitions;
mod payload;
mod product;
mod proxy;
mod races;
mod refusals;
mod stats;
mod support;
mod windows;

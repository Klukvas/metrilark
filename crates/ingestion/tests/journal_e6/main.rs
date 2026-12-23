//! E6 (2-01 S6) on the real two-node journal fixture: the product
//! `budget_sampler` loop (actual LOGIN, product SQL, `test-hooks` gates)
//! against primary + synchronous standby (PostgreSQL 18.6), the snapshot read
//! back through `BudgetSnapshotReader` → `evaluate` as ingestion does, and
//! the real `metrilark journal-guard` where the reaper or the durability mode
//! is part of the case.
//!
//! Run only by `scripts/ci/journal_e6.py` (after E3/E4 in `journal_schema.py`),
//! which reuses the E4 CLI builds, checks the exact test list and the pass
//! count. Every test is `#[ignore]`, resets the fixture as its trusted owner
//! and runs on one thread. Limits are the product limits; only cycle/key/audit
//! intervals, cycle limits and the guard's 11 min sampler bound are scaled.
mod accounting;
mod atomicity;
mod audit;
mod counted;
mod fill;
mod fixture;
mod freshness;
mod horizon;
mod keys;
mod limits;
mod modes;
mod quota_runtime;
mod r3;
mod reaper;
mod restore_seed;
mod restore_seed_actor;
mod restore_seed_release;
mod rights;
mod sampler;
mod seed;
mod seed_cases;
mod seed_evidence;
mod seed_fixture;
mod seed_resume;
mod seed_window;
mod start;
mod volume;

#[allow(dead_code)]
#[path = "../journal_e4/fixture.rs"]
mod e4;
#[allow(dead_code)]
#[path = "../journal_e3/proxy.rs"]
mod proxy;
#[allow(dead_code)]
#[path = "../journal_e3/support.rs"]
mod support;
#[path = "../journal_runtime/task_log.rs"]
mod task_log;

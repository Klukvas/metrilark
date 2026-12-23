//! E4 (2-01 S4) on the real two-node journal fixture: the actual
//! `metrilark journal-guard` process against primary + synchronous physical
//! standby (PostgreSQL 18.6), the published durability mode and the barrier.
//!
//! Run only by `scripts/ci/journal_e4.py` (after E3 in `journal_schema.py`),
//! which builds the plain and the `test-hooks` CLI, owns the containers,
//! checks the exact test list and the pass count. Every test is `#[ignore]`;
//! tests share the cluster, stop the standby and switch the parameter: one
//! thread. Entry (10 s) and reaper (20 s) run in real time; only the return
//! streak/spacing and the 11 min sampler bound are scaled (hooks build).
mod fixture;
mod modes;
mod node;
mod reaper;
mod restart;
mod returns;
mod rights;

#[allow(dead_code)]
#[path = "../journal_e3/proxy.rs"]
mod proxy;
#[allow(dead_code)]
#[path = "../journal_e3/support.rs"]
mod support;

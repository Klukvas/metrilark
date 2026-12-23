//! Rotator tests. The directory is named `tests` on purpose: the SQL source
//! boundary check (`scripts/ci/cp_source_checks.py`) skips it, so fixtures
//! here may run SQL outside the reviewed catalogue.
mod coverage;
pub(crate) mod fixture;
mod plan;
mod postgres;
mod recorder;

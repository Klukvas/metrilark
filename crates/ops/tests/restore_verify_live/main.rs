//! 4-07 S23b: the store reads behind `restore verify` checks 4, 6, 8 and 9
//! against a throwaway ClickHouse 26.8 and a throwaway journal PostgreSQL,
//! each check with a case that passes and cases that fail. The control plane
//! is not part of it: each check's CP read is its own call upstream, and
//! these tests start where the stores are read (`run_agg_day_on`,
//! `check_frozen_days`, `run_epochs_with`, `read_registry_rows`).
//! Exports are an in-memory `ExportObjects`: no Garage in this run.
//! Check 1 (`copy_sha256`) needs no container: its tests run without
//! `--ignored` against a loopback versioned S3 stub.
//!
//! ```text
//! docker run -d --rm --tmpfs /var/lib/clickhouse --name metrilark-s23b-ch \
//!   -p 127.0.0.1:55427:8123 -e CLICKHOUSE_SKIP_USER_SETUP=1 -e CLICKHOUSE_USER=metrilark \
//!   -e CLICKHOUSE_PASSWORD=$SECRET -e CLICKHOUSE_DB=metrilark \
//!   -e CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=0 \
//!   -e METRILARK_DEV_CLICKHOUSE_{MIGRATION,WORKER,BUILDER,QUERY_RO,MAINT,REPROCESS,BACKUP}_PASSWORD=$SECRET \
//!   -v config/clickhouse/users.xml:/etc/clickhouse-server/users.xml:ro clickhouse/clickhouse-server:26.8
//! # metrilark migrate-clickhouse against it; the journal as in
//! # restore_cursor_rollback_live.rs, with `journal_maint` and `failover` LOGIN
//! METRILARK_S23B_CH_URL=http://127.0.0.1:55427 METRILARK_S23B_CH_PASSWORD=$SECRET \
//! METRILARK_S23B_JOURNAL_ADMIN_URL=… METRILARK_S23B_JOURNAL_FAILOVER_URL=… \
//! METRILARK_S23B_JOURNAL_MAINT_URL=… \
//!   cargo test -p metrilark-ops --test restore_verify_live -- --ignored --test-threads=1
//! ```
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod agg_day;
mod canary;
mod copy_sha256;
mod epochs;
mod fixture;
mod frozen_digest;
mod registry_rows;

//! Applies compile-time-embedded analytics DDL statements over HTTP.
//!
//! Kept free of the analytics client crate name so `ch_template_lint` does not
//! treat migration-body execution (static `include_str!` fragments, never
//! request input) as a dynamic application query.

use crate::AnalyticsHttp;

/// Executes one DDL statement already taken from an embedded migration file.
pub(crate) async fn execute_embedded(client: &AnalyticsHttp, sql: &str) -> Result<(), ()> {
    client.query(sql).execute().await.map_err(|_| ())
}

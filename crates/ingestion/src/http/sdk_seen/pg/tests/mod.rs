//! Unit and live checks for [`super::PgSdkSeenSink`].
//!
//! Live SQL lives under this `tests/` directory so `cp_source_checks` skips it.
mod live;

use super::*;
use crate::SourceClass;
use crate::http::sdk_seen::{SdkSeenKey, SdkSeenReport, SdkVersion};
use sqlx::postgres::PgPoolOptions;
use std::time::Duration;
use uuid::Uuid;

#[test]
fn report_rows_map_onto_the_sql_composites() {
    let key = SdkSeenKey {
        project_id: Uuid::from_u128(1),
        environment_id: Uuid::from_u128(2),
        source_class: SourceClass::TrustedServer,
        version: SdkVersion {
            sdk_name: "node",
            major: 0,
            minor: 1,
            patch: 0,
        },
    };
    let input = SdkSeenInput::from(&key);
    assert_eq!(input.source_class, "trusted_server");
    assert_eq!(input.sdk_name, "node");
    assert_eq!((input.major, input.minor, input.patch), (0, 1, 0));
}

#[tokio::test]
async fn unreachable_control_plane_is_refused() {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(50))
        .connect_lazy("postgres://127.0.0.1:1/metrilark")
        .expect("lazy pool");
    let sink = PgSdkSeenSink::new(pool);
    let error = sink
        .report("dev-1", &SdkSeenReport::default())
        .await
        .expect_err("closed port");
    assert_eq!(error, ReportError::Refused);
}

//! Unit and live checks for [`super::PgOutcomeSink`].
//!
//! Live SQL lives under this `tests/` directory so `cp_source_checks` skips it.
mod live;

use super::*;
use crate::SourceClass;
use crate::http::outcome::{Outcome, OutcomeScope};
use chrono::{TimeZone as _, Utc};
use sqlx::postgres::PgPoolOptions;
use std::time::Duration;
use uuid::Uuid;

fn scope() -> OutcomeScope {
    OutcomeScope {
        project_id: Uuid::from_u128(1),
        environment_id: Uuid::from_u128(2),
        source_class: SourceClass::TrustedServer,
    }
}

#[test]
fn report_rows_map_onto_the_sql_composites() {
    let hour = Utc.with_ymd_and_hms(2026, 12, 7, 10, 0, 0).unwrap();
    let hourly = IngestOutcomeHourlyInput::from(&HourlyRow {
        scope: scope(),
        hour_utc: hour,
        outcome: Outcome::Accepted,
        events: 3,
    });
    assert_eq!(hourly.source_class, "trusted_server");
    assert_eq!(hourly.outcome, "accepted");
    assert_eq!(hourly.events, 3);
    let last = IngestOutcomeLastInput::from(&LastRow {
        scope: scope(),
        last_accepted_at: Some(hour),
        last_rejected_at: None,
        last_reject_code: Some(Outcome::RateLimited),
    });
    assert_eq!(last.last_reject_code.as_deref(), Some("rate_limited"));
}

/// An unreachable control plane must refuse before anything is written,
/// so the reporter can merge the delta into the next flush.
#[tokio::test]
async fn unreachable_control_plane_is_refused() {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(50))
        .connect_lazy("postgres://127.0.0.1:1/metrilark")
        .expect("lazy pool");
    let sink = PgOutcomeSink::new(pool);
    let error = sink
        .report("dev-1", &OutcomeReport::default())
        .await
        .expect_err("closed port");
    assert_eq!(error, ReportError::Refused);
}

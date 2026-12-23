//! The `exports` bucket of the nightly janitor and the export gauges on
//! `/metrics` (4-06 S20, ADR-0007 п. 9).
use metrilark_core::config::Settings;
use metrilark_storage::export_store::{S3ExportSettings, S3ExportStore};
use metrilark_storage::janitor::{ExportGauges, PgJanitor};
use std::time::{Duration, Instant};

/// A keyless object older than this breaks the 48 h promise of ADR-0007 п. 9.
const OVERDUE_SECONDS: i64 = 48 * 60 * 60;
/// While an object stays overdue, the alert repeats at most this often:
/// the janitor polls every minute.
const ALERT_EVERY: Duration = Duration::from_secs(60 * 60);

/// The same bucket and keys as the API's export job.
pub fn bucket(settings: &Settings) -> Result<S3ExportStore, &'static str> {
    let config = &settings.exports;
    config
        .validate(settings.env)
        .map_err(|_| "exports_configuration_invalid")?;
    S3ExportStore::new(S3ExportSettings {
        endpoint: config.endpoint.clone(),
        bucket: config.bucket.clone(),
        region: config.region.clone(),
        path_style: config.path_style,
        access_key_id: config
            .access_key_id
            .resolve("exports.access_key_id", settings.env)
            .map_err(|_| "exports_access_key_id")?,
        secret_access_key: config
            .secret_access_key
            .resolve("exports.secret_access_key", settings.env)
            .map_err(|_| "exports_secret_access_key")?,
        env: settings.env,
    })
    .map_err(|_| "exports_client")
}

/// `exports_stored_bytes` and the age of the oldest keyless object, read
/// after every janitor poll.
#[derive(Debug, Default)]
pub struct Gauges {
    last_alert: Option<Instant>,
}

impl Gauges {
    pub async fn refresh(&mut self, janitor: &PgJanitor) {
        match janitor.export_gauges().await {
            Ok(gauges) => self.show(gauges, Instant::now()),
            // The database cause is already logged by `AuthError::db`.
            Err(_) => tracing::warn!(
                target: "metrilark_worker::exports",
                code = "export_gauges_failed",
                "export gauges read failed"
            ),
        }
    }

    fn show(&mut self, gauges: ExportGauges, now: Instant) {
        metrics::gauge!("exports_stored_bytes").set(gauges.stored_bytes as f64);
        metrics::gauge!("exports_keyless_object_oldest_seconds")
            .set(gauges.oldest_keyless_seconds as f64);
        if self.alert_due(gauges, now) {
            tracing::error!(
                target: "metrilark_worker::exports",
                code = "export_object_overdue",
                "export object without a key is older than 48 hours"
            );
            self.last_alert = Some(now);
        }
    }

    fn alert_due(&self, gauges: ExportGauges, now: Instant) -> bool {
        gauges.oldest_keyless_seconds > OVERDUE_SECONDS
            && self
                .last_alert
                .is_none_or(|at| now.duration_since(at) >= ALERT_EVERY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aged(seconds: i64) -> ExportGauges {
        ExportGauges {
            stored_bytes: 0,
            oldest_keyless_seconds: seconds,
        }
    }

    #[test]
    fn overdue_alert_fires_past_48_hours_and_repeats_hourly() {
        let start = Instant::now();
        let mut gauges = Gauges::default();
        assert!(!gauges.alert_due(aged(OVERDUE_SECONDS), start));
        assert!(gauges.alert_due(aged(OVERDUE_SECONDS + 1), start));
        gauges.show(aged(OVERDUE_SECONDS + 1), start);
        let minute = start + Duration::from_secs(60);
        assert!(!gauges.alert_due(aged(OVERDUE_SECONDS + 61), minute));
        let hour = start + ALERT_EVERY;
        assert!(gauges.alert_due(aged(OVERDUE_SECONDS + 3601), hour));
    }
}

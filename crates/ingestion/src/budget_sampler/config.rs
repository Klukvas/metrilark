//! Sampler configuration (2-01 S6): validated once at start, fail fast.
//!
//! `volume_bytes` (size of the journal volume, for the free-space estimate
//! when the guard heartbeat is silent) is required and has no default: a
//! wrong default would publish free space that does not exist. Its process
//! setting is `METRILARK__JOURNAL_SAMPLER__VOLUME_BYTES` (S8 provides it).
//! Product intervals are fixed; only a `test-hooks` build may shorten them.
use super::audit::AuditThresholds;
use super::limits::{GIB, MIB};
use std::time::Duration;

pub const VOLUME_BYTES_SETTING: &str = "METRILARK__JOURNAL_SAMPLER__VOLUME_BYTES";
/// `ingest_heartbeat` key. Dev compose (2-01 S8) sets it; there is no default.
pub const INSTANCE_ID_SETTING: &str = "METRILARK__JOURNAL_SAMPLER__INSTANCE_ID";

/// Cycle cadence of the leader (ADR-0001 §9: «раз в 5 с»), also the
/// follower's lock poll and heartbeat.
pub const CYCLE_INTERVAL: Duration = Duration::from_secs(5);
/// Re-read cadence of the snapshot by ingestion (ADR-0001 §9: «раз в 2 с»).
pub const SNAPSHOT_REREAD: Duration = Duration::from_secs(2);
/// Open and previous key hours (D3: 30–60 s).
pub const KEY_REFRESH: Duration = Duration::from_secs(45);
/// One closed key hour per minute (D3).
pub const CLOSED_KEY_EVERY: Duration = Duration::from_secs(60);
/// Size reconciliation (D5).
pub const AUDIT_EVERY: Duration = Duration::from_secs(60 * 60);
/// Journal rows per cycle: keeps the write transaction far below the 20 s
/// reaper bound and still drains 4000 rows/s of backlog at 5 s cycles.
pub const CYCLE_ROWS: i64 = 20_000;
/// Journal bytes per cycle (Σ `record_bytes`); at least one row always fits.
pub const CYCLE_BYTES: i64 = 64 * 1024 * 1024;
/// Unread rows after the cycle inspected for `lag_rows` (oldest `accepted_at`).
pub const LAG_PROBE_ROWS: i64 = 1_000;
pub const MISMATCH_PERMILLE: u32 = 200;
pub const MIN_COMPARE_BYTES: u64 = GIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("budget_sampler_volume_bytes_missing")]
    VolumeBytesMissing,
    #[error("budget_sampler_volume_bytes_invalid")]
    VolumeBytesInvalid,
    #[error("budget_sampler_instance_id_invalid")]
    InstanceIdInvalid,
    #[error("budget_sampler_cycle_limits_invalid")]
    CycleLimitsInvalid,
    #[error("budget_sampler_audit_thresholds_invalid")]
    AuditThresholdsInvalid,
    #[error("budget_sampler_test_timing_invalid")]
    TimingInvalid,
}

impl ConfigError {
    pub const fn code(self) -> &'static str {
        match self {
            Self::VolumeBytesMissing => "budget_sampler_volume_bytes_missing",
            Self::VolumeBytesInvalid => "budget_sampler_volume_bytes_invalid",
            Self::InstanceIdInvalid => "budget_sampler_instance_id_invalid",
            Self::CycleLimitsInvalid => "budget_sampler_cycle_limits_invalid",
            Self::AuditThresholdsInvalid => "budget_sampler_audit_thresholds_invalid",
            Self::TimingInvalid => "budget_sampler_test_timing_invalid",
        }
    }
}

/// Timings of the loop. Product values are [`SamplerTimings::PRODUCTION`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SamplerTimings {
    pub cycle: Duration,
    pub key_refresh: Duration,
    pub closed_key_every: Duration,
    pub audit_every: Duration,
}

impl SamplerTimings {
    pub const PRODUCTION: Self = Self {
        cycle: CYCLE_INTERVAL,
        key_refresh: KEY_REFRESH,
        closed_key_every: CLOSED_KEY_EVERY,
        audit_every: AUDIT_EVERY,
    };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SamplerConfig {
    instance_id: String,
    volume_bytes: u64,
    timings: SamplerTimings,
    cycle_rows: i64,
    cycle_bytes: i64,
    audit: AuditThresholds,
}

impl SamplerConfig {
    /// Product configuration. `volume_bytes`: the raw setting, required.
    /// `instance_id`: 1–64 of `[a-z0-9-]` (the `ingest_heartbeat` key).
    pub fn new(instance_id: &str, volume_bytes: Option<&str>) -> Result<Self, ConfigError> {
        let volume_bytes = parse_volume_bytes(volume_bytes)?;
        if !valid_instance_id(instance_id) {
            return Err(ConfigError::InstanceIdInvalid);
        }
        Ok(Self {
            instance_id: instance_id.to_owned(),
            volume_bytes,
            timings: SamplerTimings::PRODUCTION,
            cycle_rows: CYCLE_ROWS,
            cycle_bytes: CYCLE_BYTES,
            audit: AuditThresholds {
                mismatch_permille: MISMATCH_PERMILLE,
                min_compare_bytes: MIN_COMPARE_BYTES,
            },
        })
    }

    /// `new` with the volume read through `lookup` (the process environment
    /// in production: `|name| std::env::var(name).ok()`).
    pub fn from_lookup(
        instance_id: &str,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        Self::new(instance_id, lookup(VOLUME_BYTES_SETTING).as_deref())
    }

    /// Both process settings. Dev compose publishes them (2-01 S8); a missing
    /// instance id is the same closed error as a malformed one.
    pub fn from_env(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let instance = lookup(INSTANCE_ID_SETTING).ok_or(ConfigError::InstanceIdInvalid)?;
        Self::new(&instance, lookup(VOLUME_BYTES_SETTING).as_deref())
    }

    /// Shorter timings, smaller cycle limits and audit thresholds for the E6
    /// tests; each value stays within its product bound.
    #[cfg(feature = "test-hooks")]
    pub fn with_test_overrides(
        self,
        timings: SamplerTimings,
        cycle_rows: i64,
        cycle_bytes: i64,
        audit: AuditThresholds,
    ) -> Result<Self, ConfigError> {
        let product = SamplerTimings::PRODUCTION;
        let within = |value: Duration, bound: Duration| !value.is_zero() && value <= bound;
        if !(within(timings.cycle, product.cycle)
            && within(timings.key_refresh, product.key_refresh)
            && within(timings.closed_key_every, product.closed_key_every)
            && within(timings.audit_every, product.audit_every))
        {
            return Err(ConfigError::TimingInvalid);
        }
        if !(1..=CYCLE_ROWS).contains(&cycle_rows) || !(1..=CYCLE_BYTES).contains(&cycle_bytes) {
            return Err(ConfigError::CycleLimitsInvalid);
        }
        if audit.mismatch_permille == 0 || audit.min_compare_bytes == 0 {
            return Err(ConfigError::AuditThresholdsInvalid);
        }
        Ok(Self {
            timings,
            cycle_rows,
            cycle_bytes,
            audit,
            ..self
        })
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub const fn volume_bytes(&self) -> u64 {
        self.volume_bytes
    }

    pub const fn timings(&self) -> SamplerTimings {
        self.timings
    }

    pub const fn cycle_rows(&self) -> i64 {
        self.cycle_rows
    }

    pub const fn cycle_bytes(&self) -> i64 {
        self.cycle_bytes
    }

    pub const fn audit(&self) -> AuditThresholds {
        self.audit
    }
}

/// Positive decimal bytes, at least 1 MiB, within `bigint`.
pub fn parse_volume_bytes(raw: Option<&str>) -> Result<u64, ConfigError> {
    let raw = raw.ok_or(ConfigError::VolumeBytesMissing)?;
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ConfigError::VolumeBytesInvalid);
    }
    let value: u64 = raw.parse().map_err(|_| ConfigError::VolumeBytesInvalid)?;
    if value < MIB || i64::try_from(value).is_err() {
        return Err(ConfigError::VolumeBytesInvalid);
    }
    Ok(value)
}

fn valid_instance_id(value: &str) -> bool {
    crate::http::outcome::InstanceId::parse(value).is_ok()
}

#[cfg(test)]
mod tests {
    use super::{
        ConfigError, INSTANCE_ID_SETTING, SamplerConfig, SamplerTimings, VOLUME_BYTES_SETTING,
        parse_volume_bytes,
    };
    use std::time::Duration;

    #[test]
    fn volume_bytes_is_required_and_has_no_default() {
        assert_eq!(
            SamplerConfig::new("ingest-1", None),
            Err(ConfigError::VolumeBytesMissing)
        );
        assert_eq!(
            SamplerConfig::from_lookup("ingest-1", |_| None),
            Err(ConfigError::VolumeBytesMissing)
        );
        for raw in [
            "",
            "-1",
            "1e9",
            " 1048576",
            "1048575",
            "9223372036854775808",
        ] {
            assert_eq!(
                parse_volume_bytes(Some(raw)),
                Err(ConfigError::VolumeBytesInvalid),
                "{raw:?}"
            );
        }
        assert_eq!(parse_volume_bytes(Some("1048576")), Ok(1_048_576));
        let config = SamplerConfig::from_lookup("ingest-1", |name| {
            (name == VOLUME_BYTES_SETTING).then(|| "107374182400".to_owned())
        })
        .expect("config");
        assert_eq!(config.volume_bytes(), 100 << 30);
        let from_env = SamplerConfig::from_env(|name| match name {
            VOLUME_BYTES_SETTING => Some("42949672960".into()),
            INSTANCE_ID_SETTING => Some("dev-journal-1".into()),
            _ => None,
        })
        .expect("env");
        assert_eq!(from_env.instance_id(), "dev-journal-1");
        assert_eq!(from_env.volume_bytes(), 40 << 30);
        assert_eq!(
            SamplerConfig::from_env(|_| None),
            Err(ConfigError::InstanceIdInvalid)
        );
    }

    #[test]
    fn product_values_are_exact_and_the_instance_id_is_closed() {
        let config = SamplerConfig::new("ingest-1-a-b", Some("1073741824")).expect("config");
        let t = config.timings();
        assert_eq!(t, SamplerTimings::PRODUCTION);
        assert_eq!(t.cycle, Duration::from_secs(5));
        assert_eq!(t.key_refresh, Duration::from_secs(45));
        assert!((30..=60).contains(&t.key_refresh.as_secs()));
        assert_eq!(t.closed_key_every, Duration::from_secs(60));
        assert_eq!(t.audit_every, Duration::from_secs(3600));
        assert_eq!(super::SNAPSHOT_REREAD, Duration::from_secs(2));
        assert_eq!(config.cycle_rows(), 20_000);
        assert_eq!(config.cycle_bytes(), 64 << 20);
        assert_eq!(config.audit().mismatch_permille, 200);
        assert_eq!(config.audit().min_compare_bytes, 1 << 30);
        for bad in [
            "",
            "a b",
            "ä",
            "x;y",
            "Upper",
            "a.b",
            "a_b",
            &"a".repeat(65),
        ] {
            assert_eq!(
                SamplerConfig::new(bad, Some("1073741824")),
                Err(ConfigError::InstanceIdInvalid),
                "{bad:?}"
            );
        }
    }

    #[cfg(feature = "test-hooks")]
    #[test]
    fn test_overrides_stay_within_product_bounds() {
        use crate::budget_sampler::audit::AuditThresholds;
        let base = SamplerConfig::new("t", Some("1073741824")).expect("config");
        let fast = SamplerTimings {
            cycle: Duration::from_millis(200),
            key_refresh: Duration::from_secs(1),
            closed_key_every: Duration::from_secs(1),
            audit_every: Duration::from_secs(2),
        };
        let audit = AuditThresholds {
            mismatch_permille: 200,
            min_compare_bytes: 1,
        };
        assert!(
            base.clone()
                .with_test_overrides(fast, 10, 4_096, audit)
                .is_ok()
        );
        let slow = SamplerTimings {
            cycle: Duration::from_secs(6),
            ..fast
        };
        assert_eq!(
            base.clone().with_test_overrides(slow, 10, 4_096, audit),
            Err(ConfigError::TimingInvalid)
        );
        assert_eq!(
            base.with_test_overrides(fast, 0, 4_096, audit),
            Err(ConfigError::CycleLimitsInvalid)
        );
    }
}

//! Packet and backpressure limits for the processing cycle (ADR-0006 §3).
//!
//! Hard numbers are fixed by capacity §2 / ADR-0006; [`BatchProfile`] is the
//! typed config surface S5 will load from `[processing]`.

use std::time::Duration;

use metrilark_core::config::ProcessingSettings;

/// Soft flush: 50 000 rows.
pub const MAX_ROWS: u32 = 50_000;
/// Soft flush: 32 MiB of `record_bytes`.
pub const MAX_BYTES: u64 = 32 << 20;
/// Soft flush after the first row of a packet.
pub const SOFT_FLUSH: Duration = Duration::from_secs(2);
/// Hard upper bound on packet age (capacity §2).
pub const HARD_FLUSH: Duration = Duration::from_secs(5);
/// At most two CH write+CAS pipelines outstanding.
pub const MAX_IN_FLIGHT: usize = 2;
/// Empty-cycle checkpoint cadence (ADR-0006 §3).
pub const EMPTY_CHECKPOINT: Duration = Duration::from_secs(5);
/// Watermark lag from a covered cycle's `T_k` (ADR-0001 §8).
pub const WATERMARK_LAG: Duration = Duration::from_secs(31);
/// ClickHouse `worker` profile `receive_timeout` / `send_timeout`.
pub const CH_TIMEOUT: Duration = Duration::from_secs(60);
/// `org_processed_bytes` upserts per packet (data-model / capacity ADR-0001 bis).
pub const MAX_ORGS_PER_PACKET: usize = 100;

/// Typed batch / backpressure / timeout profile (config defaults match consts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchProfile {
    pub max_rows: u32,
    pub max_bytes: u64,
    pub soft_flush: Duration,
    pub hard_flush: Duration,
    pub max_in_flight: usize,
    pub empty_checkpoint: Duration,
    pub watermark_lag: Duration,
    pub ch_timeout: Duration,
}

impl Default for BatchProfile {
    fn default() -> Self {
        Self {
            max_rows: MAX_ROWS,
            max_bytes: MAX_BYTES,
            soft_flush: SOFT_FLUSH,
            hard_flush: HARD_FLUSH,
            max_in_flight: MAX_IN_FLIGHT,
            empty_checkpoint: EMPTY_CHECKPOINT,
            watermark_lag: WATERMARK_LAG,
            ch_timeout: CH_TIMEOUT,
        }
    }
}

impl From<&ProcessingSettings> for BatchProfile {
    fn from(settings: &ProcessingSettings) -> Self {
        Self {
            max_rows: settings.max_rows,
            max_bytes: settings.max_bytes,
            soft_flush: Duration::from_millis(settings.soft_flush_ms),
            hard_flush: Duration::from_millis(settings.hard_flush_ms),
            max_in_flight: settings.max_in_flight,
            empty_checkpoint: Duration::from_millis(settings.empty_checkpoint_ms),
            watermark_lag: Duration::from_millis(settings.watermark_lag_ms),
            ch_timeout: Duration::from_millis(settings.ch_timeout_ms),
        }
    }
}

impl From<ProcessingSettings> for BatchProfile {
    fn from(settings: ProcessingSettings) -> Self {
        Self::from(&settings)
    }
}

impl BatchProfile {
    /// Rebuild the config section, keeping an explicit stream name.
    pub fn into_processing_settings(self, stream: impl Into<String>) -> ProcessingSettings {
        ProcessingSettings {
            max_rows: self.max_rows,
            max_bytes: self.max_bytes,
            soft_flush_ms: u64::try_from(self.soft_flush.as_millis()).unwrap_or(u64::MAX),
            hard_flush_ms: u64::try_from(self.hard_flush.as_millis()).unwrap_or(u64::MAX),
            max_in_flight: self.max_in_flight,
            empty_checkpoint_ms: u64::try_from(self.empty_checkpoint.as_millis())
                .unwrap_or(u64::MAX),
            watermark_lag_ms: u64::try_from(self.watermark_lag.as_millis()).unwrap_or(u64::MAX),
            ch_timeout_ms: u64::try_from(self.ch_timeout.as_millis()).unwrap_or(u64::MAX),
            stream: stream.into(),
        }
    }

    /// ADR / capacity defaults; rejects any profile that loosens the hard flush
    /// above 5 s or raises in-flight above 2.
    pub fn validated(self) -> Result<Self, BatchProfileError> {
        if self.max_rows == 0 || self.max_rows > MAX_ROWS {
            return Err(BatchProfileError::MaxRows);
        }
        if self.max_bytes == 0 || self.max_bytes > MAX_BYTES {
            return Err(BatchProfileError::MaxBytes);
        }
        if self.soft_flush == Duration::ZERO || self.soft_flush > SOFT_FLUSH {
            return Err(BatchProfileError::SoftFlush);
        }
        if self.hard_flush == Duration::ZERO || self.hard_flush > HARD_FLUSH {
            return Err(BatchProfileError::HardFlush);
        }
        if self.soft_flush > self.hard_flush {
            return Err(BatchProfileError::SoftAboveHard);
        }
        if self.max_in_flight == 0 || self.max_in_flight > MAX_IN_FLIGHT {
            return Err(BatchProfileError::MaxInFlight);
        }
        if self.empty_checkpoint == Duration::ZERO || self.empty_checkpoint > EMPTY_CHECKPOINT {
            return Err(BatchProfileError::EmptyCheckpoint);
        }
        if self.watermark_lag != WATERMARK_LAG {
            return Err(BatchProfileError::WatermarkLag);
        }
        if self.ch_timeout != CH_TIMEOUT {
            return Err(BatchProfileError::ChTimeout);
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BatchProfileError {
    #[error("processing.max_rows must be 1..={MAX_ROWS}")]
    MaxRows,
    #[error("processing.max_bytes must be 1..={MAX_BYTES}")]
    MaxBytes,
    #[error("processing.soft_flush must be 1..={SOFT_FLUSH:?}")]
    SoftFlush,
    #[error("processing.hard_flush must be 1..={HARD_FLUSH:?}")]
    HardFlush,
    #[error("processing.soft_flush must not exceed hard_flush")]
    SoftAboveHard,
    #[error("processing.max_in_flight must be 1..={MAX_IN_FLIGHT}")]
    MaxInFlight,
    #[error("processing.empty_checkpoint must be 1..={EMPTY_CHECKPOINT:?}")]
    EmptyCheckpoint,
    #[error("processing.watermark_lag must equal {WATERMARK_LAG:?}")]
    WatermarkLag,
    #[error("processing.ch_timeout must equal {CH_TIMEOUT:?}")]
    ChTimeout,
}

/// Accumulates rows until a flush condition fires.
#[derive(Debug, Clone)]
pub struct PacketAccumulator {
    profile: BatchProfile,
    rows: u32,
    bytes: u64,
    first_row_at: Option<std::time::Instant>,
}

impl PacketAccumulator {
    pub fn new(profile: BatchProfile) -> Self {
        Self {
            profile,
            rows: 0,
            bytes: 0,
            first_row_at: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rows == 0
    }

    pub fn rows(&self) -> u32 {
        self.rows
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Record one journal row. Returns true when the packet must flush now.
    pub fn push(&mut self, record_bytes: u32, now: std::time::Instant) -> bool {
        if self.first_row_at.is_none() {
            self.first_row_at = Some(now);
        }
        self.rows = self.rows.saturating_add(1);
        self.bytes = self.bytes.saturating_add(u64::from(record_bytes));
        self.should_flush(now)
    }

    pub fn should_flush(&self, now: std::time::Instant) -> bool {
        if self.rows == 0 {
            return false;
        }
        if self.rows >= self.profile.max_rows || self.bytes >= self.profile.max_bytes {
            return true;
        }
        let Some(started) = self.first_row_at else {
            return false;
        };
        let age = now.saturating_duration_since(started);
        age >= self.profile.soft_flush || age >= self.profile.hard_flush
    }

    pub fn clear(&mut self) {
        self.rows = 0;
        self.bytes = 0;
        self.first_row_at = None;
    }
}

/// Limits concurrent CH write → CAS pipelines to [`BatchProfile::max_in_flight`].
#[derive(Debug)]
pub struct InFlightGate {
    permits: tokio::sync::Semaphore,
    cap: usize,
}

impl InFlightGate {
    pub fn new(profile: BatchProfile) -> Self {
        Self {
            permits: tokio::sync::Semaphore::new(profile.max_in_flight),
            cap: profile.max_in_flight,
        }
    }

    pub fn capacity(&self) -> usize {
        self.cap
    }

    pub fn available(&self) -> usize {
        self.permits.available_permits()
    }

    pub async fn acquire(&self) -> tokio::sync::SemaphorePermit<'_> {
        self.permits
            .acquire()
            .await
            .expect("InFlightGate semaphore is never closed")
    }

    pub fn try_acquire(&self) -> Option<tokio::sync::SemaphorePermit<'_>> {
        self.permits.try_acquire().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn defaults_match_adr_and_validate() {
        let profile = BatchProfile::default();
        assert_eq!(profile.max_rows, 50_000);
        assert_eq!(profile.max_bytes, 32 << 20);
        assert_eq!(profile.soft_flush, Duration::from_secs(2));
        assert_eq!(profile.hard_flush, Duration::from_secs(5));
        assert_eq!(profile.max_in_flight, 2);
        assert_eq!(profile.empty_checkpoint, Duration::from_secs(5));
        assert_eq!(profile.watermark_lag, Duration::from_secs(31));
        assert_eq!(profile.ch_timeout, Duration::from_secs(60));
        assert_eq!(profile.validated().unwrap(), profile);
    }

    #[test]
    fn rejects_looser_than_adr_caps() {
        let loose_flight = BatchProfile {
            max_in_flight: 3,
            ..BatchProfile::default()
        };
        assert_eq!(
            loose_flight.validated(),
            Err(BatchProfileError::MaxInFlight)
        );
        let loose_hard = BatchProfile {
            hard_flush: Duration::from_secs(6),
            ..BatchProfile::default()
        };
        assert_eq!(loose_hard.validated(), Err(BatchProfileError::HardFlush));
    }

    #[test]
    fn packet_flushes_on_rows_bytes_and_time() {
        let profile = BatchProfile::default();
        let mut acc = PacketAccumulator::new(profile);
        let t0 = Instant::now();
        assert!(!acc.push(100, t0));
        for _ in 1..50_000 {
            assert!(!acc.should_flush(t0));
            let full = acc.push(100, t0);
            if acc.rows() == 50_000 {
                assert!(full);
            }
        }
        assert!(acc.should_flush(t0));

        let mut acc = PacketAccumulator::new(profile);
        let huge = (32 << 20) as u32;
        assert!(acc.push(huge, t0));

        let mut acc = PacketAccumulator::new(profile);
        assert!(!acc.push(100, t0));
        assert!(acc.should_flush(t0 + Duration::from_secs(2)));
        assert!(acc.should_flush(t0 + Duration::from_secs(5)));
    }

    #[tokio::test]
    async fn in_flight_caps_at_two() {
        let gate = InFlightGate::new(BatchProfile::default());
        assert_eq!(gate.capacity(), 2);
        let a = gate.try_acquire().expect("1");
        let b = gate.try_acquire().expect("2");
        assert!(gate.try_acquire().is_none());
        drop(a);
        assert!(gate.try_acquire().is_some());
        drop(b);
    }

    #[test]
    fn processing_settings_round_trip_through_batch_profile() {
        let settings = ProcessingSettings::default();
        let profile = BatchProfile::from(&settings);
        assert_eq!(profile.validated().unwrap(), BatchProfile::default());
        let back = profile.into_processing_settings(settings.stream.clone());
        assert_eq!(back.max_rows, settings.max_rows);
        assert_eq!(back.max_bytes, settings.max_bytes);
        assert_eq!(back.soft_flush_ms, settings.soft_flush_ms);
        assert_eq!(back.hard_flush_ms, settings.hard_flush_ms);
        assert_eq!(back.max_in_flight, settings.max_in_flight);
        assert_eq!(back.empty_checkpoint_ms, settings.empty_checkpoint_ms);
        assert_eq!(back.watermark_lag_ms, settings.watermark_lag_ms);
        assert_eq!(back.ch_timeout_ms, settings.ch_timeout_ms);
        assert_eq!(back.stream, settings.stream);
    }
}

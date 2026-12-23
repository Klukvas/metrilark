//! Debt is measured in events, so resizing cannot forgive a consumed burst.
use tokio::time::Instant;

#[derive(Clone, Copy, Debug)]
pub(super) struct Limit {
    pub rate: f64,
    pub capacity: f64,
    pub scale: f64,
}
impl Limit {
    pub fn scaled(rate: u32, capacity: u32, n_live: Option<u64>) -> Self {
        let scale =
            super::nominal::SCALE / n_live.unwrap_or(super::nominal::UNKNOWN_LIVE).max(1) as f64;
        Self {
            rate: f64::from(rate) * scale,
            capacity: f64::from(capacity) * scale,
            scale,
        }
    }
    pub fn rescaled(self, scale: f64) -> Self {
        Self {
            rate: self.rate / self.scale * scale,
            capacity: self.capacity / self.scale * scale,
            scale,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Bucket {
    pub debt: f64,
    pub limit: Limit,
    at: Instant,
    scale_mark: f64,
}
impl Bucket {
    pub fn new(limit: Limit, at: Instant) -> Self {
        Self {
            debt: 0.0,
            limit,
            at,
            scale_mark: 0.0,
        }
    }
    pub fn resized(&self, limit: Limit, now: Instant) -> Self {
        // The elapsed interval belongs to the old published rate.
        let debt = (self.debt
            - now.saturating_duration_since(self.at).as_secs_f64() * self.limit.rate)
            .max(0.0)
            .min(limit.capacity);
        Self {
            debt,
            limit,
            at: now,
            scale_mark: self.scale_mark,
        }
    }
    pub fn at_scale(limit: Limit, now: Instant, integral: f64) -> Self {
        Self {
            scale_mark: integral,
            ..Self::new(limit, now)
        }
    }
    pub fn at_integral(&self, limit: Limit, now: Instant, integral: f64) -> Self {
        let elapsed = (integral - self.scale_mark).max(0.0);
        Self {
            debt: (self.debt - elapsed * self.limit.rate / self.limit.scale)
                .max(0.0)
                .min(limit.capacity),
            limit,
            at: now,
            scale_mark: integral,
        }
    }
    pub fn accepts(&self, count: usize) -> bool {
        self.debt + count as f64 <= self.limit.capacity + 1e-9
    }
    pub fn debit(&self, count: usize) -> Self {
        Self {
            debt: self.debt + count as f64,
            ..self.clone()
        }
    }
    pub fn retry(&self, count: usize) -> u16 {
        self.retry_bounded(count, 60)
    }
    pub fn retry_bounded(&self, count: usize, maximum: u16) -> u16 {
        // Retry when the refused event count has replenished (ADR-0004 §4).
        (((self.debt + count as f64 - self.limit.capacity).max(0.0) / self.limit.rate).ceil()
            as u16)
            .clamp(1, maximum)
    }
}

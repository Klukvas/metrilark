//! Explicit, opt-in timings for the ignored login enumeration harness.
use std::{
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
type Samples = Vec<(&'static str, Duration)>;

/// Disabled by default; only a harness explicitly attaches a shared collector.
#[derive(Clone, Debug, Default)]
pub struct Timing {
    samples: Option<Arc<Mutex<Samples>>>,
}
impl Timing {
    pub fn enabled() -> Self {
        Self {
            samples: Some(Arc::new(Mutex::new(Vec::new()))),
        }
    }
    fn record(&self, name: &'static str, duration: Duration) {
        if let Some(samples) = &self.samples {
            samples.lock().expect("timings").push((name, duration));
        }
    }
    pub fn point(&self, name: &'static str) {
        self.record(name, Duration::ZERO);
    }
    pub fn phase(&self, name: &'static str) -> Phase<'_> {
        Phase {
            timing: self,
            name,
            start: self.samples.as_ref().map(|_| Instant::now()),
        }
    }
    pub async fn collect<T>(&self, future: impl Future<Output = T>) -> (T, Samples) {
        let result = future.await;
        let samples = self.samples.as_ref().map_or_else(Vec::new, |samples| {
            std::mem::take(&mut *samples.lock().expect("timings"))
        });
        (result, samples)
    }
}
#[derive(Debug)]
pub struct Phase<'a> {
    timing: &'a Timing,
    name: &'static str,
    start: Option<Instant>,
}
impl Drop for Phase<'_> {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            self.timing.record(self.name, start.elapsed());
        }
    }
}

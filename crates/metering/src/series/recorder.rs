//! In-memory recorder for the series tests: the crate has no exporter.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use metrics::{
    Counter, CounterFn, Gauge, GaugeFn, Histogram, Key, KeyName, Metadata, Recorder, SharedString,
    Unit,
};

type Labels = Vec<(String, String)>;
type Series = BTreeMap<(String, Labels), f64>;

/// Counters sum their increments (a registered counter reads 0); a gauge reads
/// its last `set`, and nothing before the first one.
#[derive(Clone, Default)]
pub(crate) struct Recorded {
    counters: Arc<Mutex<Series>>,
    gauges: Arc<Mutex<Series>>,
}

struct Cell {
    series: Arc<Mutex<Series>>,
    key: (String, Labels),
}

impl CounterFn for Cell {
    fn increment(&self, value: u64) {
        *self
            .series
            .lock()
            .expect("counters")
            .entry(self.key.clone())
            .or_insert(0.0) += value as f64;
    }
    fn absolute(&self, _: u64) {}
}

impl GaugeFn for Cell {
    fn increment(&self, _: f64) {}
    fn decrement(&self, _: f64) {}
    fn set(&self, value: f64) {
        self.series
            .lock()
            .expect("gauges")
            .insert(self.key.clone(), value);
    }
}

fn cell_key(key: &Key) -> (String, Labels) {
    let mut labels: Labels = key
        .labels()
        .map(|label| (label.key().to_owned(), label.value().to_owned()))
        .collect();
    labels.sort();
    (key.name().to_owned(), labels)
}

impl Recorder for Recorded {
    fn describe_counter(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_gauge(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_histogram(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn register_counter(&self, key: &Key, _: &Metadata<'_>) -> Counter {
        let key = cell_key(key);
        self.counters
            .lock()
            .expect("counters")
            .entry(key.clone())
            .or_insert(0.0);
        Counter::from_arc(Arc::new(Cell {
            series: self.counters.clone(),
            key,
        }))
    }
    fn register_gauge(&self, key: &Key, _: &Metadata<'_>) -> Gauge {
        Gauge::from_arc(Arc::new(Cell {
            series: self.gauges.clone(),
            key: cell_key(key),
        }))
    }
    fn register_histogram(&self, _: &Key, _: &Metadata<'_>) -> Histogram {
        Histogram::noop()
    }
}

fn lookup(series: &Mutex<Series>, name: &str, labels: &[(&str, &str)]) -> Option<f64> {
    let mut labels: Labels = labels
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    labels.sort();
    series
        .lock()
        .expect("series")
        .get(&(name.to_owned(), labels))
        .copied()
}

impl Recorded {
    /// Runs `body` with this recorder installed on the current thread.
    pub(crate) fn run<R>(&self, body: impl FnOnce() -> R) -> R {
        metrics::with_local_recorder(self, body)
    }

    pub(crate) fn counter(&self, name: &str, labels: &[(&str, &str)]) -> Option<f64> {
        lookup(&self.counters, name, labels)
    }

    pub(crate) fn gauge(&self, name: &str, labels: &[(&str, &str)]) -> Option<f64> {
        lookup(&self.gauges, name, labels)
    }

    /// Every label key published by any series.
    pub(crate) fn label_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = [&self.counters, &self.gauges]
            .into_iter()
            .flat_map(|series| {
                series
                    .lock()
                    .expect("series")
                    .keys()
                    .flat_map(|(_, labels)| labels.iter().map(|(key, _)| key.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        keys.sort();
        keys.dedup();
        keys
    }
}

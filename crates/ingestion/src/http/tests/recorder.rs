//! Minimal in-memory counter and gauge recorder: the ingestion crate has no exporter.
use metrics::{
    Counter, CounterFn, Gauge, GaugeFn, Histogram, Key, KeyName, Metadata, Recorder, SharedString,
    Unit,
};
use std::sync::{Arc, Mutex};

type Samples = Arc<Mutex<Vec<(String, Vec<(String, String)>, u64)>>>;
type Gauges = Arc<Mutex<Vec<(String, f64)>>>;

#[derive(Clone, Default)]
pub struct CounterLog(Samples, Gauges);
struct GaugeSink {
    name: String,
    values: Gauges,
}
impl GaugeFn for GaugeSink {
    fn increment(&self, _: f64) {}
    fn decrement(&self, _: f64) {}
    fn set(&self, value: f64) {
        self.values
            .lock()
            .expect("gauges")
            .push((self.name.clone(), value));
    }
}
struct Sink {
    name: String,
    labels: Vec<(String, String)>,
    samples: Samples,
}
impl CounterFn for Sink {
    fn increment(&self, value: u64) {
        self.samples
            .lock()
            .expect("samples")
            .push((self.name.clone(), self.labels.clone(), value));
    }
    fn absolute(&self, _: u64) {}
}
impl Recorder for CounterLog {
    fn describe_counter(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_gauge(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_histogram(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn register_counter(&self, key: &Key, _: &Metadata<'_>) -> Counter {
        let mut labels: Vec<_> = key
            .labels()
            .map(|label| (label.key().to_owned(), label.value().to_owned()))
            .collect();
        labels.sort();
        Counter::from_arc(Arc::new(Sink {
            name: key.name().to_owned(),
            labels,
            samples: self.0.clone(),
        }))
    }
    fn register_gauge(&self, key: &Key, _: &Metadata<'_>) -> Gauge {
        Gauge::from_arc(Arc::new(GaugeSink {
            name: key.name().to_owned(),
            values: self.1.clone(),
        }))
    }
    fn register_histogram(&self, _: &Key, _: &Metadata<'_>) -> Histogram {
        Histogram::noop()
    }
}
impl CounterLog {
    /// Sum of increments for the counter with exactly these labels.
    pub fn total(&self, name: &str, labels: &[(&str, &str)]) -> u64 {
        let mut expected: Vec<_> = labels
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        expected.sort();
        self.0
            .lock()
            .expect("samples")
            .iter()
            .filter(|(sample, actual, _)| sample == name && *actual == expected)
            .map(|(_, _, value)| value)
            .sum()
    }
    /// The last value set on the gauge with this name.
    pub fn gauge(&self, name: &str) -> Option<f64> {
        self.1
            .lock()
            .expect("gauges")
            .iter()
            .rev()
            .find(|(gauge, _)| gauge == name)
            .map(|(_, value)| *value)
    }
    /// Every recorded label value and metric name, to scan for leaked markers.
    pub fn text(&self) -> String {
        format!("{:?}", self.0.lock().expect("samples"))
    }
}

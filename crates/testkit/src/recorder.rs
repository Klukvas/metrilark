//! An in-memory `metrics` recorder for one test: counters are summed, a gauge
//! keeps its last value. A series is named as Prometheus shows it, with its
//! labels sorted: `name{a="x",b="y"}`.
use metrics::{
    Counter, CounterFn, Gauge, GaugeFn, Histogram, Key, KeyName, Metadata, Recorder, SharedString,
    Unit,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(Debug, Default)]
struct Samples {
    counters: BTreeMap<String, u64>,
    gauges: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, Default)]
pub struct Recorded(Arc<Mutex<Samples>>);

struct Series {
    name: String,
    samples: Arc<Mutex<Samples>>,
}

impl CounterFn for Series {
    fn increment(&self, value: u64) {
        let mut samples = self.samples.lock().expect("samples");
        *samples.counters.entry(self.name.clone()).or_default() += value;
    }
    fn absolute(&self, _: u64) {}
}

impl GaugeFn for Series {
    fn increment(&self, _: f64) {}
    fn decrement(&self, _: f64) {}
    fn set(&self, value: f64) {
        let mut samples = self.samples.lock().expect("samples");
        samples.gauges.insert(self.name.clone(), value);
    }
}

impl Recorded {
    fn series(&self, key: &Key) -> Arc<Series> {
        let mut labels: Vec<_> = key
            .labels()
            .map(|label| format!("{}=\"{}\"", label.key(), label.value()))
            .collect();
        labels.sort();
        let name = if labels.is_empty() {
            key.name().to_owned()
        } else {
            format!("{}{{{}}}", key.name(), labels.join(","))
        };
        Arc::new(Series {
            name,
            samples: self.0.clone(),
        })
    }

    /// The sum of a counter series; zero when it was never incremented.
    pub fn counter(&self, series: &str) -> u64 {
        let samples = self.0.lock().expect("samples");
        samples.counters.get(series).copied().unwrap_or_default()
    }

    /// The last value of a gauge series; `None` when it was never set.
    pub fn gauge(&self, series: &str) -> Option<f64> {
        self.0.lock().expect("samples").gauges.get(series).copied()
    }
}

impl Recorder for Recorded {
    fn describe_counter(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_gauge(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_histogram(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn register_counter(&self, key: &Key, _: &Metadata<'_>) -> Counter {
        Counter::from_arc(self.series(key))
    }
    fn register_gauge(&self, key: &Key, _: &Metadata<'_>) -> Gauge {
        Gauge::from_arc(self.series(key))
    }
    fn register_histogram(&self, _: &Key, _: &Metadata<'_>) -> Histogram {
        Histogram::noop()
    }
}

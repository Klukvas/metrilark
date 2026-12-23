//! Journal task events as the process logs them (4-08 S6): catalog events
//! under the production JSON subscriber, one parsed line each. Shared with
//! E6 through `#[path]`.
use metrilark_core::telemetry::{self, LogFormat};
use serde_json::Value;
use std::io;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Captured(Mutex<Vec<u8>>);

impl io::Write for &Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("sink").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The lines `log` writes under the production JSON subscriber.
pub fn logged(log: impl FnOnce()) -> Vec<Value> {
    let sink = Arc::new(Captured::default());
    let subscriber =
        telemetry::subscriber(LogFormat::Json, Some("info"), Arc::clone(&sink)).expect("valid");
    tracing::subscriber::with_default(subscriber, log);
    let text = String::from_utf8(sink.0.lock().expect("sink").clone()).expect("UTF-8");
    text.lines()
        .map(|line| serde_json::from_str(line).expect("one JSON object per line"))
        .collect()
}

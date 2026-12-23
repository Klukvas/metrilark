//! Journal task events under the production JSON subscriber (4-08 S6): what
//! the process would write to stdout, one parsed line per event.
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

/// Runs `log` under the production JSON subscriber: the parsed lines and the
/// raw text.
pub(crate) fn logged(log: impl FnOnce()) -> (Vec<Value>, String) {
    let sink = Arc::new(Captured::default());
    let subscriber =
        telemetry::subscriber(LogFormat::Json, Some("info"), Arc::clone(&sink)).expect("valid");
    tracing::subscriber::with_default(subscriber, log);
    let text = String::from_utf8(sink.0.lock().expect("sink").clone()).expect("UTF-8");
    let lines = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("one JSON object per line"))
        .collect();
    (lines, text)
}

/// The event's own keys: everything but the formatter's.
pub(crate) fn keys(line: &Value) -> Vec<&str> {
    let mut keys: Vec<_> = line
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .filter(|key| !["timestamp", "level", "target"].contains(key))
        .collect();
    keys.sort_unstable();
    keys
}

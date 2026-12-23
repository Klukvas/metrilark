//! A `MakeWriter` that redacts every log line before it reaches its sink.
//!
//! The formatter writes one event per writer: it formats the whole line into
//! a buffer and calls `write_all` once. The writer collects those bytes and
//! redacts and forwards them when dropped, so a line is never split between
//! a redacted and an unredacted half.
//!
//! In production every line comes from `SafeLayer`, which has already
//! validated each value. This second pass is kept on purpose as defence in
//! depth: a bug in the visitor must not reach stdout. It is cheap because
//! strict shapes skip the text scan (ticket 1-14A); do not remove it.

use std::io::{self, Write};

use tracing_subscriber::fmt::MakeWriter;

use super::redact::{redact_json_value, redact_text};
use super::routes::RouteReader;

/// JSON and Pretty both validate safe scalar fields. Text is reserved for
/// standalone diagnostics and applies only the secondary patterns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Json,
    Text,
    Pretty,
}

#[derive(Debug, Clone)]
pub struct RedactingMakeWriter<M> {
    inner: M,
    mode: Mode,
    routes: RouteReader,
}

impl<M> RedactingMakeWriter<M> {
    pub fn new(inner: M, mode: Mode) -> Self {
        Self::with_routes(inner, mode, RouteReader::default())
    }

    pub fn with_routes(inner: M, mode: Mode, routes: RouteReader) -> Self {
        Self {
            inner,
            mode,
            routes,
        }
    }
}

impl<'a, M> MakeWriter<'a> for RedactingMakeWriter<M>
where
    M: MakeWriter<'a>,
{
    type Writer = RedactingWriter<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        RedactingWriter {
            inner: self.inner.make_writer(),
            mode: self.mode,
            buffer: Vec::new(),
            routes: self.routes.clone(),
        }
    }
}

#[derive(Debug)]
pub struct RedactingWriter<W: Write> {
    inner: W,
    mode: Mode,
    buffer: Vec<u8>,
    routes: RouteReader,
}

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    /// Nothing reaches the sink before the event is complete; see `Drop`.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<W: Write> RedactingWriter<W> {
    fn redacted(&self) -> String {
        let Ok(text) = std::str::from_utf8(&self.buffer) else {
            return "{\"level\":\"ERROR\",\"message\":\"log line dropped: invalid UTF-8\"}\n"
                .to_owned();
        };
        match self.mode {
            Mode::Text => redact_text(text).into_owned(),
            Mode::Json | Mode::Pretty => text
                .split_terminator('\n')
                .filter(|line| !line.trim().is_empty())
                .map(|line| {
                    let safe = redact_json_value(line, &self.routes);
                    let text = if self.mode == Mode::Pretty {
                        serde_json::to_string_pretty(&safe).unwrap_or_else(|_| safe.to_string())
                    } else {
                        safe.to_string()
                    };
                    text + "\n"
                })
                .collect(),
        }
    }
}

impl<W: Write> Drop for RedactingWriter<W> {
    fn drop(&mut self) {
        if self.buffer.is_empty() {
            return;
        }
        let output = self.redacted();
        // A log sink that cannot be written to has nowhere to report its own
        // failure; the formatter ignores the same error for plain stdout.
        let _ = self
            .inner
            .write_all(output.as_bytes())
            .and_then(|()| self.inner.flush());
    }
}

#[cfg(test)]
mod tests {
    use super::super::redact::REDACTED;
    use super::super::samples::Captured;
    use super::*;

    #[test]
    fn nothing_reaches_the_sink_until_the_event_is_complete() {
        let sink = Captured::default();
        let make = RedactingMakeWriter::new(sink.clone(), Mode::Json);
        let mut writer = make.make_writer();
        writer
            .write_all(br#"{"message":"listening"#)
            .expect("buffered");
        assert!(sink.text().is_empty());
        writer.write_all(b"\"}\n").expect("buffered");
        drop(writer);
        assert_eq!(sink.text(), "{\"message\":\"listening\"}\n");
    }

    #[test]
    fn text_mode_redacts_patterns() {
        let sink = Captured::default();
        let make = RedactingMakeWriter::new(sink.clone(), Mode::Text);
        let mut writer = make.make_writer();
        writer
            .write_all(b"  error: from 203.0.113.42\n")
            .expect("buffered");
        drop(writer);
        assert_eq!(sink.text(), format!("  error: from {REDACTED}\n"));
    }
}

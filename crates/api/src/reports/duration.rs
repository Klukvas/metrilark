//! The `report_class` duration SLO of an admitted report.

use super::REPORT_DURATION;
use metrilark_query::ReportClass;
use std::time::Instant;

/// Records `REPORT_DURATION` on Drop if the happy path did not call [`Self::record`].
pub(super) struct DurationGuard {
    class: ReportClass,
    started: Instant,
    done: bool,
}

impl DurationGuard {
    pub(super) fn new(class: ReportClass) -> Self {
        Self {
            class,
            started: Instant::now(),
            done: false,
        }
    }

    pub(super) fn record(&mut self) {
        if !self.done {
            metrics::histogram!(REPORT_DURATION, "report_class" => self.class.as_str())
                .record(self.started.elapsed().as_secs_f64());
            self.done = true;
        }
    }
}

impl Drop for DurationGuard {
    fn drop(&mut self) {
        self.record();
    }
}

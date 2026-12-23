use super::events::RuntimeEvent;
use crate::budget_sampler::SamplerEvent;
use crate::journal_cleanup::CleanupEvent;
use crate::journal_lifecycle::LifecycleEvent;

/// One event of a journal task, as the sink of the runtime receives it.
#[derive(Clone, Copy, Debug)]
pub enum TaskEvent<'a> {
    Sampler(&'a SamplerEvent),
    Cleanup(&'a CleanupEvent),
    Lifecycle(&'a LifecycleEvent),
    Runtime(&'a RuntimeEvent),
}

impl TaskEvent<'_> {
    /// The `task` label of `journal_task_events_total`.
    pub const fn task(self) -> &'static str {
        match self {
            Self::Sampler(_) => "budget_sampler",
            Self::Cleanup(_) => "journal_cleanup",
            Self::Lifecycle(_) => "journal_lifecycle",
            Self::Runtime(_) => "journal_runtime",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Sampler(event) => event.code(),
            Self::Cleanup(event) => event.code(),
            Self::Lifecycle(event) => event.code(),
            Self::Runtime(event) => event.code(),
        }
    }

    pub fn level(self) -> &'static str {
        match self {
            Self::Sampler(event) => event.level(),
            Self::Cleanup(event) => event.level(),
            Self::Lifecycle(event) => event.level(),
            Self::Runtime(event) => event.level(),
        }
    }

    /// The production transport. Sampler, cleanup and runtime events are
    /// catalog events through `tracing` (4-08 S6); a lifecycle event has no
    /// catalog entries yet and stays a closed JSON line on stderr.
    pub fn log(self) {
        match self {
            Self::Sampler(event) => event.log(),
            Self::Cleanup(event) => event.log(),
            Self::Runtime(event) => event.log(),
            Self::Lifecycle(event) => {
                super::report_line(&mut std::io::stderr().lock(), &event.json_line());
            }
        }
    }
}

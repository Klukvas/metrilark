//! Immutable, subscriber-local route catalogue. Only the startup owner can publish.

use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

pub const UNMATCHED: &str = "[unmatched]";

#[derive(Debug, Clone, Default)]
pub struct RouteReader(Arc<OnceLock<BTreeSet<&'static str>>>);

#[derive(Debug)]
pub struct RoutePublisher(RouteReader);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlreadyPublished;

/// Independent pairs do not share state, even in concurrent tests.
pub fn registry() -> (RouteReader, RoutePublisher) {
    let reader = RouteReader::default();
    (reader.clone(), RoutePublisher(reader))
}

impl RouteReader {
    /// A template is logged only if it was published and passed the text
    /// redaction at publish time; every other value becomes [`UNMATCHED`].
    pub fn resolve<'a>(&self, candidate: &'a str) -> &'a str {
        if self
            .0
            .get()
            .is_some_and(|routes| routes.contains(candidate))
        {
            candidate
        } else {
            UNMATCHED
        }
    }
}

impl RoutePublisher {
    /// A repeat of the same snapshot is harmless; a new snapshot cannot expand it.
    ///
    /// Templates are static, so the text redaction runs once here instead of
    /// on every lookup: a template it would change is never published.
    pub fn publish(
        &self,
        routes: impl IntoIterator<Item = &'static str>,
    ) -> Result<usize, AlreadyPublished> {
        let mut dropped = 0;
        let snapshot = routes
            .into_iter()
            .filter(|template| {
                let safe = super::redact::redact_text(template).as_ref() == *template;
                dropped += usize::from(!safe);
                safe
            })
            .collect::<BTreeSet<_>>();
        match self.0.0.set(snapshot) {
            Ok(()) => Ok(dropped),
            Err(snapshot) if self.0.0.get() == Some(&snapshot) => Ok(dropped),
            Err(_) => Err(AlreadyPublished),
        }
    }
}

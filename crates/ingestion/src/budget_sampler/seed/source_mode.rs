//! The unseeded bootstrap journal supports only certified read-only
//! observations. A generic capture or a marker write requires a new epoch.
use super::{
    ArtifactKind, Closed, Cursor, LiveBaseline, Operation, OrganizationScope, Receipt, sql,
};
use metrilark_metering::restore_capture::RecoverySeal;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SourceMode {
    Live,
    Seed,
}

impl Operation {
    /// Validate the complete source/target relationship before dispatch.
    /// An unchanged journal is a read-only observation, never a seed.
    pub fn unchanged_journal(&self) -> Result<bool, Closed> {
        Ok(self.source_mode()? == SourceMode::Live)
    }

    pub(super) fn source_mode(&self) -> Result<SourceMode, Closed> {
        self.validate()?;
        let source = self.source.cp_cursor.origin;
        if self.target.epoch > source.epoch {
            return Ok(SourceMode::Seed);
        }
        if self.target != source
            || source.epoch != 1
            || self.source.prior_input_body.is_some()
            || self.source.hourly_body.is_some()
        {
            return Err(Closed::Provenance);
        }
        if self.scope.organization != OrganizationScope::All {
            return Err(Closed::Scope);
        }
        Ok(SourceMode::Live)
    }

    pub(super) fn require_seed(&self) -> Result<(), Closed> {
        match self.source_mode()? {
            SourceMode::Seed => Ok(()),
            SourceMode::Live => Err(Closed::Provenance),
        }
    }

    pub(super) fn capture_mode(&self, seal: Option<&RecoverySeal>) -> Result<SourceMode, Closed> {
        let mode = self.source_mode()?;
        if mode == SourceMode::Live {
            super::sink_actor::certified::validate(self, seal.ok_or(Closed::Provenance)?)?;
        }
        Ok(mode)
    }

    // Bootstrap has no allocator operation. In particular a pending hold,
    // a verified predecessor or a later failed switch cannot stand in for
    // this observation. Do not construct a marker for an unchanged journal.
    pub(super) fn live_cursor(&self, state: sql::State) -> Result<Cursor, Closed> {
        let cursor = state.cursor;
        self.live_observation(state)?;
        Ok(cursor)
    }

    fn live_observation(&self, state: sql::State) -> Result<LiveBaseline, Closed> {
        if self.source_mode()? != SourceMode::Live {
            return Err(Closed::Provenance);
        }
        let cursor = state.cursor;
        let observation = LiveBaseline::first_observation(self.operation_id, self.target, state)?;
        if cursor.position > self.source.frozen_cut.position {
            return Err(Closed::SourceChanged);
        }
        Ok(observation)
    }

    /// Only a complete, unchanged first generation can own this reference.
    /// The caller still needs the original status from the sampler.
    pub fn live_window_reference(&self, cursor: Cursor) -> Result<Option<uuid::Uuid>, Closed> {
        if !self.unchanged_journal()?
            || cursor.position.is_none()
            || cursor != self.source.frozen_cut
        {
            return Ok(None);
        }
        LiveBaseline::first_reference(self.operation_id, cursor).map(Some)
    }

    pub(super) fn confirm_live_source(
        &self,
        source: &Receipt,
        state: sql::State,
    ) -> Result<Option<LiveBaseline>, Closed> {
        // At step 9 the sampler must still be quiescent. Advancement is
        // permitted only by the separate post-admission window check.
        let env = &source.envelope;
        if source.receipt_id.is_nil()
            || env.binding != self.binding(ArtifactKind::SeedSource)
            || env.sha256 == [0; 32]
            || env.row_count == 0
            || env.row_count > env.byte_count
            || env.byte_count > super::MAX_FILE_BYTES
        {
            return Err(Closed::Provenance);
        }
        let cursor = state.cursor;
        let baseline = self.live_observation(state)?;
        if cursor != env.cursor {
            return Err(Closed::SourceChanged);
        }
        Ok(self.live_window_reference(cursor)?.map(|_| baseline))
    }
}

#[cfg(test)]
#[path = "source_mode_tests.rs"]
mod tests;

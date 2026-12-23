//! Restore-only SEED producer (2-03). The trusted 4-07 CLI quiesces ingestion,
//! sampler, cleanup and ledger writers, validates external proof context, and
//! supplies the operation/target/final receipt. This API never opens admission.
mod capture;
mod control;
mod evidence;
mod fetch;
#[cfg(any(test, feature = "test-hooks"))]
pub mod fixtures;
#[cfg(feature = "test-hooks")]
pub use fixtures::{CountingControlPlane, MemorySeedSink, RecordsStream};
mod input;
mod provenance;
mod release;
mod resume;
mod session;
pub mod sink_actor;
mod source_mode;
mod sql;
mod status;
pub use status::LiveBaseline;
mod stream;
mod types;
mod window;
pub use window::{confirm_seed_window, replay_seed};
mod worker;
pub use worker::WorkerSeed;

pub use control::{
    CP_RETRY_INTERVAL, CP_STATEMENT_TIMEOUT, CP_WAIT_PAGE_AFTER, PgSeedControlPlane,
    SeedControlPlane, ledger_digest,
};
pub use stream::{ReadRequest, Readback, Record, SeedSink, SeedStream, encode};
pub use types::{
    ArtifactKind, Binding, Closed, Cursor, Envelope, FinalLedgerReceipt, LedgerRow,
    MAX_BUFFER_BYTES, MAX_FILE_BYTES, MAX_STORE_BYTES, Marker, Operation, OrganizationScope,
    Origin, Outcome, PAGE_ROWS, Position, QuotaKey, QuotaRow, Receipt, RetainedRow, Scope,
    SeedEvent, SourceContext,
};

use capture::{Hourly, OverlapStream, SourceStream};
use input::{buffer_input, quota_image, validate_input};
use source_mode::SourceMode;
use sqlx::PgConnection;
use sqlx::postgres::PgConnectOptions;
use std::collections::VecDeque;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldSource {
    pub source: Receipt,
    pub overlap: Receipt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedInput {
    pub source: Receipt,
    pub input: Receipt,
    pub marker: Marker,
}

#[cfg(feature = "test-hooks")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SeedFailpoint {
    #[default]
    None,
    BeforeCommit,
    AfterCommit,
}

type EventSink = Box<dyn FnMut(SeedEvent) + Send>;

/// One dedicated budget_sampler session, holding the existing leader lock.
pub struct SeedProducer<S, C> {
    connection: PgConnection,
    sink: S,
    cp: C,
    events: EventSink,
    #[cfg(feature = "test-hooks")]
    failpoint: SeedFailpoint,
}

impl<S, C> std::fmt::Debug for SeedProducer<S, C> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SeedProducer")
            .finish_non_exhaustive()
    }
}

impl<S: SeedSink, C: SeedControlPlane> SeedProducer<S, C> {
    pub async fn connect(options: &PgConnectOptions, cp: C, sink: S) -> Result<Self, Closed> {
        let mut connection = super::leader::connect(options)
            .await
            .map_err(|_| Closed::Session)?;
        if !super::leader::try_lead(&mut connection)
            .await
            .map_err(|_| Closed::Database)?
        {
            return Err(Closed::NotLeader);
        }
        Ok(Self {
            connection,
            sink,
            cp,
            events: Box::new(|_| {}),
            #[cfg(feature = "test-hooks")]
            failpoint: SeedFailpoint::None,
        })
    }

    /// Where operator events go (the 4-07 CLI logs them); dropped by default.
    pub fn on_event(&mut self, events: impl FnMut(SeedEvent) + Send + 'static) {
        self.events = Box::new(events);
    }

    #[cfg(feature = "test-hooks")]
    pub fn set_failpoint(&mut self, failpoint: SeedFailpoint) {
        self.failpoint = failpoint;
    }

    pub async fn hold_old_source(&mut self, operation: &Operation) -> Result<HeldSource, Closed> {
        operation.require_seed()?;
        if let Some(source) = self.slot(operation, ArtifactKind::SeedSource).await? {
            self.check_source(operation, &source).await?;
            let overlap = match self.slot(operation, ArtifactKind::SeedOverlap).await? {
                Some(overlap) => overlap,
                None => self.resume_overlap(operation, &source).await?,
            };
            self.check_overlap(operation, &source, &overlap).await?;
            self.hold_marker(operation, &source).await?;
            return Ok(HeldSource { source, overlap });
        }
        self.capture_new(operation, None).await
    }

    async fn capture_new(
        &mut self,
        operation: &Operation,
        ordinary: Option<Box<metrilark_metering::restore_capture::RecoverySeal>>,
    ) -> Result<HeldSource, Closed> {
        let mode = operation.capture_mode(ordinary.as_deref())?;
        let (snapshot, _, clock) = sql::begin_read(&mut self.connection).await?;
        let result = self
            .capture(operation, snapshot, ordinary, clock, mode)
            .await;
        // A capture refusal keeps its own reason over a failed end of the read.
        let ended = self.end_read(result.is_ok()).await;
        let held = result?;
        ended?;
        self.check_source(operation, &held.source).await?;
        self.check_overlap(operation, &held.source, &held.overlap)
            .await?;
        if mode == SourceMode::Seed {
            self.hold_marker(operation, &held.source).await?;
        }
        Ok(held)
    }

    async fn capture(
        &mut self,
        operation: &Operation,
        snapshot: String,
        ordinary: Option<Box<metrilark_metering::restore_capture::RecoverySeal>>,
        clock: chrono::DateTime<chrono::Utc>,
        mode: SourceMode,
    ) -> Result<HeldSource, Closed> {
        let state = sql::state(&mut self.connection).await?;
        let (cursor, raw_source, marker) = match mode {
            SourceMode::Live => (operation.live_cursor(state)?, true, None),
            SourceMode::Seed => {
                if state.cursor.origin != operation.source.cp_cursor.origin {
                    return Err(Closed::Provenance);
                }
                (
                    state.cursor,
                    state.cursor.origin.epoch == 1 && state.phase.is_none(),
                    state.marker,
                )
            }
        };
        let true_hourly = raw_source && capture::retained_hours(&operation.scope, clock);
        let coverage = if true_hourly {
            None
        } else {
            if raw_source && operation.source.hourly_body.is_none() {
                return Err(Closed::Coverage);
            }
            Some(self.hourly(operation, cursor).await?)
        };
        let provenance = if raw_source {
            VecDeque::new()
        } else {
            let previous = marker.as_ref().ok_or(Closed::FoldedOnly)?;
            provenance::prior_seed(&mut self.sink, operation, previous).await?
        };
        let mut stream = SourceStream {
            connection: &mut self.connection,
            operation: operation.clone(),
            cursor,
            snapshot: snapshot.clone(),
            true_hourly,
            ordinary,
            provenance,
            header_sent: false,
            after: None,
            rows: VecDeque::new(),
            complete: false,
        };
        let source = self
            .sink
            .put(&operation.binding(ArtifactKind::SeedSource), &mut stream)
            .await?;
        let mut stream = OverlapStream {
            connection: &mut self.connection,
            operation: operation.clone(),
            source: source.clone(),
            snapshot,
            recaptured: None,
            header_sent: false,
            after: operation.source.cp_cursor.position,
            rows: VecDeque::new(),
            complete: operation.source.frozen_cut.position.is_none(),
            coverage,
            retained: Hourly::new(),
        };
        let overlap = self
            .sink
            .put(&operation.binding(ArtifactKind::SeedOverlap), &mut stream)
            .await?;
        Ok(HeldSource { source, overlap })
    }

    async fn hold_marker(&mut self, operation: &Operation, source: &Receipt) -> Result<(), Closed> {
        operation.require_seed()?;
        self.begin_write().await?;
        let result = async {
            let state = sql::state(&mut self.connection).await?;
            if let Some(marker) = state.marker {
                if marker.operation_id == operation.operation_id
                    && marker.target == operation.target
                    && marker.source_sha256 == source.envelope.sha256
                {
                    return Ok(());
                }
                if marker.target == operation.target {
                    return Err(Closed::Conflict);
                }
            }
            if state.cursor != source.envelope.cursor {
                return Err(Closed::Provenance);
            }
            sql::held(&mut self.connection, operation, source).await
        }
        .await;
        self.end_write(result).await
    }

    pub async fn final_staged(
        &mut self,
        operation: &Operation,
        ledger: &FinalLedgerReceipt,
    ) -> Result<StagedInput, Closed> {
        operation.require_seed()?;
        if ledger.receipt_id.is_nil()
            || ledger.operation_id != operation.operation_id
            || ledger.target != operation.target
            || ledger.cursor.origin != operation.target
        {
            return Err(Closed::FinalReceipt);
        }
        ledger.cursor.validate()?;
        if operation.scope.organization != OrganizationScope::All {
            return Err(Closed::Scope);
        }
        let source = self
            .slot(operation, ArtifactKind::SeedSource)
            .await?
            .ok_or(Closed::Partial)?;
        self.check_source(operation, &source).await?;
        let overlap = self
            .slot(operation, ArtifactKind::SeedOverlap)
            .await?
            .ok_or(Closed::Partial)?;
        self.check_overlap(operation, &source, &overlap).await?;
        let input = match self.slot(operation, ArtifactKind::SeedInput).await? {
            Some(input) => input,
            None => {
                let state = sql::state(&mut self.connection).await?;
                Self::target_state(operation, &state)?;
                if state.marker.is_some()
                    || state.phase.as_deref() != Some("held_old_source")
                    || state.seeded_epoch == Some(operation.target.epoch)
                {
                    return Err(Closed::Partial);
                }
                self.capture_input(operation, ledger, &source).await?
            }
        };
        let marker = validate_input(&mut self.sink, operation, &source, &input).await?;
        // The exact final receipt is part of the immutable header, not just its ID.
        self.check_final_receipt(&input, ledger).await?;
        self.begin_write().await?;
        let result = async {
            let state = sql::state(&mut self.connection).await?;
            Self::target_state(operation, &state)?;
            if let Some(existing) = state.marker {
                let mut expected = marker.clone();
                expected.verified = existing.verified;
                if existing != expected {
                    return Err(Closed::Conflict);
                }
                return Ok(());
            }
            sql::staged(&mut self.connection, &marker).await
        }
        .await;
        self.end_write(result).await?;
        Ok(StagedInput {
            source,
            input,
            marker,
        })
    }

    /// The CP snapshot and the journal suffix are complete and checked in
    /// memory before the create-once slot exists: a CP failure until then is
    /// retried and never leaves a partial slot behind.
    async fn capture_input(
        &mut self,
        operation: &Operation,
        ledger: &FinalLedgerReceipt,
        source: &Receipt,
    ) -> Result<Receipt, Closed> {
        let image = fetch::fetch_ledger(&mut self.cp, ledger, &mut *self.events).await?;
        let mut input = buffer_input(
            &mut self.connection,
            operation,
            source,
            ledger,
            image,
            &mut *self.events,
        )
        .await?;
        self.sink
            .put(&operation.binding(ArtifactKind::SeedInput), &mut input)
            .await
    }

    pub async fn apply_verified(&mut self, operation: &Operation) -> Outcome {
        match self.apply(operation).await {
            Ok((marker, true)) => Outcome::AlreadyVerified(marker),
            Ok((marker, false)) => Outcome::Verified(marker),
            Err(reason) => Outcome::Closed(reason),
        }
    }

    async fn apply(&mut self, operation: &Operation) -> Result<(Marker, bool), Closed> {
        operation.require_seed()?;
        let source = self
            .slot(operation, ArtifactKind::SeedSource)
            .await?
            .ok_or(Closed::Partial)?;
        self.check_source(operation, &source).await?;
        let input = self
            .slot(operation, ArtifactKind::SeedInput)
            .await?
            .ok_or(Closed::Partial)?;
        let marker = validate_input(&mut self.sink, operation, &source, &input).await?;
        // The transaction runs under transaction_timeout: no sink read inside.
        let rows = quota_image(&mut self.sink, &input).await?;
        self.begin_write().await?;
        // A refused or crashed apply rolls back and keeps its own reason.
        let result = self.apply_transaction(operation, &rows, &marker).await;
        let already = self.end_write(result).await?;
        #[cfg(feature = "test-hooks")]
        if !already && self.failpoint == SeedFailpoint::AfterCommit {
            return Err(Closed::InjectedCrash);
        }
        let mut verified = marker;
        verified.verified = true;
        Ok((verified, already))
    }

    async fn apply_transaction(
        &mut self,
        operation: &Operation,
        rows: &[QuotaRow],
        marker: &Marker,
    ) -> Result<bool, Closed> {
        let state = sql::state(&mut self.connection).await?;
        Self::target_state(operation, &state)?;
        let existing = state.marker.as_ref().ok_or(Closed::Partial)?;
        let mut expected = marker.clone();
        expected.verified = existing.verified;
        if *existing != expected {
            return Err(Closed::Conflict);
        }
        if existing.verified {
            session::committed_marker(operation, &state)?;
            return Ok(true);
        }
        if state.seeded_epoch == Some(operation.target.epoch) {
            return Err(Closed::Conflict);
        }
        sql::clear_quota(&mut self.connection).await?;
        for batch in rows.chunks(PAGE_ROWS as usize) {
            sql::insert_quota(&mut self.connection, batch).await?;
        }
        sql::apply(&mut self.connection, marker).await?;
        #[cfg(feature = "test-hooks")]
        if self.failpoint == SeedFailpoint::BeforeCommit {
            return Err(Closed::InjectedCrash);
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests;

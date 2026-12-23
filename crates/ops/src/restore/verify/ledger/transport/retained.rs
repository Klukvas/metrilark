//! Actor readback for ordinary replay. The original source and overlap
//! already live in the certified slots. Do not invent an archive decision
//! or ask the worker for another copy of the pre-replay certificate.
use super::{
    ArtifactKind, Closed, HeldSource, HourlyEvidenceRequest, SeedStore, WindowConsistency,
    challenge, live, position, route, seed,
};
use crate::restore::cp_failover::ledger_gap::gap_operation;
use crate::restore::{
    cp_restore::ledger::held::project_hours, journal::exposure::ExposureSnapshot,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Debug)]
pub struct RetainedHours {
    pub(in crate::restore) pin: [u8; 32],
    pub(in crate::restore) seal: metrilark_metering::restore_capture::RecoverySeal,
    source: HeldSource,
}

impl RetainedHours {
    /// Called only while the original allocation is paused. The caller
    /// keeps this pin separately from the actor before allowing replay.
    pub fn first_pin(
        store: &SeedStore,
        op: &seed::Operation,
        pause: Uuid,
        journal: &ExposureSnapshot,
        request: &HourlyEvidenceRequest,
        window: &WindowConsistency,
    ) -> Result<[u8; 32], Closed> {
        Self::read(store, op, pause, journal, request, window).map(|v| v.pin)
    }

    /// The expected pin belongs to the original restore operation.
    /// This read cannot reserve slots or replace lost inputs.
    pub fn reopen(
        store: &SeedStore,
        op: &seed::Operation,
        pause: Uuid,
        journal: &ExposureSnapshot,
        request: &HourlyEvidenceRequest,
        window: &WindowConsistency,
        expected: [u8; 32],
    ) -> Result<HeldSource, Closed> {
        let saved = Self::read(store, op, pause, journal, request, window)?;
        if expected == [0; 32] || saved.pin != expected {
            return Err(Closed::Conflict);
        }
        Ok(saved.source)
    }

    pub(in crate::restore) fn read(
        store: &SeedStore,
        op: &seed::Operation,
        pause: Uuid,
        journal: &ExposureSnapshot,
        request: &HourlyEvidenceRequest,
        window: &WindowConsistency,
    ) -> Result<Self, Closed> {
        journal
            .check_operation(op)
            .map_err(|_| Closed::Provenance)?;
        let cut = op.source.frozen_cut;
        let through = cut.position.map(position);
        let (binding, cursor) = challenge(request, through)?;
        let WindowConsistency::NotApplicable(status) = window else {
            return Err(Closed::Provenance);
        };
        let pin = op.live_window_reference(cut)?.ok_or(Closed::Provenance)?;
        if !op.unchanged_journal()?
            || cursor != cut
            || binding != op.binding(ArtifactKind::SeedVerification)
            || status.status_receipt_id != pin
        {
            return Err(Closed::Coverage);
        }
        let route = route(request, window, through)?;
        let check = || {
            store.check_source_intent(op, pause)?;
            let baseline = store.read_live(op.operation_id, op.target, pin)?;
            if !baseline.first_generation_at(cut) {
                return Err(Closed::Conflict);
            }
            Ok(())
        };
        check()?;
        let (held, input) = store.retained_journal(op)?;
        // Use the step 9 decision again, including ordinary certificate,
        // highwater and continuity. A gap must use the archive path.
        if gap_operation(op.operation_id, op.source.cp_cursor, &input.seal, journal)
            .map_err(|_| Closed::Coverage)?
            .is_some()
        {
            return Err(Closed::Coverage);
        }
        let source = live::seal(request, through, &route, project_hours(input.counts)?)?;
        let (again, witness) = store.read_certified(op)?;
        if again != held || witness != input.seal {
            return Err(Closed::Conflict);
        }
        check()?;
        let digest = source.body.as_ref().ok_or(Closed::Partial)?.sha256;
        let mut hash = Sha256::new().chain_update(b"metrilark-retained-hours-v1\0");
        serde_json::to_writer(
            &mut hash,
            &(pause, op, journal, pin, held.source, held.overlap, digest),
        )
        .map_err(|_| Closed::Envelope)?;
        Ok(Self {
            pin: hash.finalize().into(),
            seal: input.seal,
            source,
        })
    }
}

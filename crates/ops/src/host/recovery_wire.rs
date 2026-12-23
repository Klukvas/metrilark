//! One supervisor-owned stream, distinct from all service sockets. The
//! parent sends exactly one job, the actor selects first capture or retry,
//! and no reservation is made until the parent acknowledges that choice.
use super::{Binding, Closed, Plan};
use crate::restore::cp_restore::ledger::gap::GapCorrection;
use crate::restore::cp_restore::ledger::held::{CorrectionPin, HeldWindow};
pub(super) use crate::restore::services::frame::{end, read, write};
use crate::restore::{core::adjudication::ExposureState, journal::exposure::ExposureSnapshot};
use chrono::{DateTime, Utc};
use metrilark_ingestion::budget_sampler::seed::sink_actor::gap::Prearchive;
use metrilark_ingestion::budget_sampler::seed::{
    ArtifactKind, Operation, Receipt, sink_actor::gap::ReceiptRef,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Job {
    pub slot: String,
    pub sampler_uid: u32,
    pub op: Operation,
    pub step: Step,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "step", deny_unknown_fields)]
pub(super) enum Step {
    Hours {
        job: Box<super::HoursJob>,
    },
    RetainedAudit {
        pause: Uuid,
        journal: Box<ExposureSnapshot>,
    },
    Retained {
        pause: Uuid,
        journal: Box<ExposureSnapshot>,
        expected: Option<[u8; 32]>,
    },
    Before {
        exposure_id: Uuid,
        journal: Box<ExposureSnapshot>,
    },
    Reopen {
        source: ReceiptRef,
    },
    Prepare {
        source: ReceiptRef,
        archive: Option<ReceiptRef>,
        receipt: Box<Receipt>,
        corrections: CorrectionPin,
    },
    Gap {
        source: ReceiptRef,
        archive: Option<ReceiptRef>,
        expected: Option<Box<Receipt>>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Intent {
    CaptureHours,
    ConfirmHours,
    RecheckHours,
    CaptureSource,
    ConfirmOnly,
    Reopen,
    Prepare,
    CaptureGap,
    ReplayGap,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "step", deny_unknown_fields)]
pub(super) enum ResultPin {
    Retained {
        pause: Uuid,
        operation: Uuid,
        digest: Option<[u8; 32]>,
    },
    Collected {
        receipt: Box<super::hours::Collection>,
    },
    Rechecked {
        proof: Box<super::hours::Proof>,
        challenge: [u8; 32],
    },
    Compared {
        proof: Box<super::hours::Proof>,
        reply: Box<super::hours::Reply>,
    },
    Hours {
        proof: Box<super::hours::Proof>,
    },
    Prepared {
        original: Box<Prearchive>,
        #[serde(skip)]
        rows: Vec<GapCorrection>,
    },
    Before {
        source: ReceiptRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<HeldWindow>,
        sealed_until: DateTime<Utc>,
    },
    Gap {
        receipt: Box<Receipt>,
        corrections: CorrectionPin,
    },
}

fn reference(r: &ReceiptRef) -> bool {
    !r.id.is_nil() && r.sha256 != [0; 32]
}

impl Job {
    pub fn binding(&self) -> Result<Binding, Closed> {
        self.op.unchanged_journal()?;
        let origin = self.op.source.cp_cursor.origin;
        let kind = match &self.step {
            // The two-read audit is never a producer job.
            Step::RetainedAudit { .. } => return Err(Closed::Session),
            Step::Hours { job } => job.kind(&self.op)?,
            Step::Retained {
                pause,
                journal,
                expected,
            } => {
                if self.slot != "slot_a" || pause.is_nil() || *expected == Some([0; 32]) {
                    return Err(Closed::Provenance);
                }
                crate::restore::services::retained::status_pin(&self.op, journal)?;
                ArtifactKind::SeedSource
            }
            Step::Before {
                exposure_id,
                journal,
            } => {
                let high = &journal.highwater;
                journal
                    .check_operation(&self.op)
                    .map_err(|_| Closed::Provenance)?;
                let floor = high.qualified_floor_p.ok_or(Closed::Provenance)?;
                crate::restore::core::adjudication::check_suffix(high, &journal.suffix, floor)
                    .map_err(|_| Closed::Provenance)?;
                let cut = journal.suffix.cut.or(high.covered_cut).map(|p| {
                    metrilark_ingestion::budget_sampler::seed::Position {
                        txid: p.txid,
                        seq: p.seq,
                    }
                });
                if exposure_id.is_nil()
                    || high.state != ExposureState::KnownClear
                    || high.origin.dataset_id != origin.dataset_id
                    || high.origin.activation_id != origin.activation_id
                    || high.origin.epoch != origin.epoch
                    || origin.epoch != 1
                    || high.covered_cut.is_none()
                    || self.op.scope.from_hour > floor
                    || high.continuity_id.is_none_or(|id| id.is_nil())
                    || high.origin != journal.suffix.origin
                    || cut != journal.frozen_cut.position
                    || journal.oldest > cut
                    || journal.oldest.is_none()
                    || self.op.source.cp_cursor.position.is_none()
                    || self.op.source.cp_cursor.position >= journal.oldest
                    || journal
                        .h0_hour
                        .and_then(|h| h.checked_add_signed(chrono::Duration::hours(1)))
                        != Some(self.op.scope.to_hour)
                    || journal.h0_positions.is_none_or(|hash| hash == [0; 32])
                {
                    return Err(Closed::Provenance);
                }
                ArtifactKind::SeedSource
            }
            Step::Reopen { source } => {
                if !reference(source) {
                    return Err(Closed::Provenance);
                }
                ArtifactKind::SeedSource
            }
            Step::Prepare {
                source,
                archive,
                receipt,
                corrections,
            } => {
                if !reference(source)
                    || archive.as_ref().is_some_and(|p| !reference(p))
                    || !self.valid_gap(receipt)
                    || !corrections.valid()
                {
                    return Err(Closed::Provenance);
                }
                ArtifactKind::SeedGapActuals
            }
            Step::Gap {
                source,
                archive,
                expected,
            } => {
                if !reference(source)
                    || archive.as_ref().is_some_and(|p| !reference(p))
                    || expected.as_deref().is_some_and(|r| !self.valid_gap(r))
                {
                    return Err(Closed::Provenance);
                }
                ArtifactKind::SeedGapActuals
            }
        };
        Ok(self.op.binding(kind))
    }

    pub fn authorize(&self, intent: Intent) -> Result<Option<Plan>, Closed> {
        match (&self.step, intent) {
            (Step::Hours { job }, intent) if intent == job.intent() => Ok(Some(job.plan())),
            (Step::Retained { expected: None, .. }, Intent::CaptureSource) => {
                Ok(Some(Plan::BeforeArchive))
            }
            (
                Step::Retained {
                    expected: Some(_), ..
                },
                Intent::ConfirmOnly,
            ) => Ok(Some(Plan::ConfirmOnly)),
            (Step::Before { .. }, Intent::CaptureSource) => Ok(Some(Plan::BeforeArchive)),
            (Step::Before { .. }, Intent::ConfirmOnly) => Ok(Some(Plan::ConfirmOnly)),
            (Step::Reopen { .. }, Intent::Reopen) => Ok(None),
            (Step::Prepare { .. }, Intent::Prepare) => Ok(None),
            (Step::Gap { expected: None, .. }, Intent::CaptureGap) => Ok(Some(Plan::Gap)),
            (Step::Gap { .. }, Intent::ReplayGap) => Ok(None),
            _ => Err(Closed::Session),
        }
    }

    fn valid_gap(&self, receipt: &Receipt) -> bool {
        reference(&ReceiptRef::from(receipt))
            && receipt.envelope.binding == self.op.binding(ArtifactKind::SeedGapActuals)
            && receipt.envelope.row_count > 0
            && receipt.envelope.row_count <= receipt.envelope.byte_count
            && receipt.envelope.byte_count
                <= metrilark_ingestion::budget_sampler::seed::MAX_FILE_BYTES
            && receipt.envelope.cursor == self.op.source.cp_cursor
    }

    pub fn validate(&self, result: &ResultPin) -> Result<(), Closed> {
        self.binding()?;
        if let ResultPin::Before { window, .. } = result {
            HeldWindow::check(&self.op, *window)?;
        }
        match (&self.step, result) {
            (
                Step::Retained {
                    pause, expected, ..
                },
                ResultPin::Retained {
                    pause: saved,
                    operation,
                    digest,
                },
            ) if operation == &self.op.operation_id
                && pause == saved
                && digest.is_some() == expected.is_some()
                && *digest != Some([0; 32]) =>
            {
                Ok(())
            }
            (Step::Hours { job }, ResultPin::Collected { receipt }) => {
                job.validate_collection(&self.op, receipt).map(drop)
            }
            (Step::Hours { job }, ResultPin::Rechecked { proof, challenge })
                if job.closing() && job.challenge(&self.op)? == *challenge =>
            {
                job.validate(&self.op, proof).map(drop)
            }
            (Step::Hours { job }, ResultPin::Compared { proof, reply }) => {
                job.validate(&self.op, proof)?;
                job.validate_reply(&self.op, reply)
            }
            (Step::Hours { job }, ResultPin::Hours { proof }) if !job.compares() => {
                job.validate(&self.op, proof).map(drop)
            }
            (Step::Prepare { source, .. }, ResultPin::Prepared { original, .. })
                if original.operation == self.op && original.pin()? == *source =>
            {
                Ok(())
            }
            (
                Step::Before { exposure_id, .. },
                ResultPin::Before {
                    source,
                    sealed_until,
                    ..
                },
            ) if reference(source)
                && source.id == *exposure_id
                && crate::restore::core::aligned_hour(*sealed_until) =>
            {
                Ok(())
            }
            (
                Step::Reopen { source },
                ResultPin::Before {
                    source: value,
                    sealed_until,
                    ..
                },
            ) if source == value && crate::restore::core::aligned_hour(*sealed_until) => Ok(()),
            (
                Step::Gap { expected, .. },
                ResultPin::Gap {
                    receipt,
                    corrections,
                },
            ) if corrections.valid()
                && self.valid_gap(receipt)
                && expected.as_ref().is_none_or(|pin| pin == receipt) =>
            {
                Ok(())
            }
            _ => Err(Closed::Conflict),
        }
    }
}

// The already committed row count fixes the exact number and size of
// pages. Even a zero-row result still requires a valid header and EOF.
const PAGE: usize = 96;
use tokio::io::{AsyncRead, AsyncWrite};

pub(super) async fn write_rows(
    socket: &mut (impl AsyncWrite + Unpin),
    rows: &[GapCorrection],
    pin: CorrectionPin,
) -> Result<(), Closed> {
    if !pin.valid() || rows.len() as u64 != pin.count {
        return Err(Closed::Conflict);
    }
    for page in rows.chunks(PAGE) {
        write(socket, &page).await?;
    }
    Ok(())
}

pub(super) async fn read_rows(
    socket: &mut (impl AsyncRead + Unpin),
    pin: CorrectionPin,
) -> Result<Vec<GapCorrection>, Closed> {
    if !pin.valid() {
        return Err(Closed::Conflict);
    }
    let count = usize::try_from(pin.count).map_err(|_| Closed::Cap)?;
    let mut rows: Vec<GapCorrection> = Vec::new();
    while rows.len() < count {
        let page: Vec<GapCorrection> = read(socket).await?;
        if page.len() != PAGE.min(count - rows.len()) {
            return Err(Closed::Partial);
        }
        for row in page {
            if row.key.env_kind.len() > 16
                || row.key.source_class.len() > 16
                || rows.last().is_some_and(|last| last.key >= row.key)
            {
                return Err(Closed::Conflict);
            }
            rows.push(row);
        }
    }
    Ok(rows)
}

impl Job {
    pub(super) async fn send_result(
        &self,
        socket: &mut (impl AsyncWrite + Unpin),
        result: &ResultPin,
    ) -> Result<(), Closed> {
        self.validate(result)?;
        write(socket, result).await?;
        if let (Step::Prepare { corrections, .. }, ResultPin::Prepared { rows, .. }) =
            (&self.step, result)
        {
            write_rows(socket, rows, *corrections).await?;
        }
        Ok(())
    }

    pub(super) async fn receive_result(
        &self,
        socket: &mut (impl AsyncRead + Unpin),
    ) -> Result<ResultPin, Closed> {
        let result = self.receive_body(socket).await?;
        end(socket).await?;
        Ok(result)
    }

    pub(super) async fn receive_body(
        &self,
        socket: &mut (impl AsyncRead + Unpin),
    ) -> Result<ResultPin, Closed> {
        let mut result: ResultPin = read(socket).await?;
        self.validate(&result)?;
        if let (Step::Prepare { corrections, .. }, ResultPin::Prepared { rows, .. }) =
            (&self.step, &mut result)
        {
            *rows = read_rows(socket, *corrections).await?;
        }
        Ok(result)
    }
}

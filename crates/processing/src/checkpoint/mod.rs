//! Tagged `ingest_checkpoint` projection (ADR-0006 §4 / R4).
//!
//! Producer validates tag/NULL invariants before any RowBinary INSERT.
//! Decode rejects partial NULL, unknown tags and foreign origin before rebase.

use chrono::{DateTime, Utc};
use clickhouse::Row;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CheckpointError {
    #[error("checkpoint tag/NULL invariant violated")]
    TagNullInvariant,
    #[error("unknown checkpoint position_kind {0}")]
    UnknownTag(u8),
    #[error("partial NULL journal position")]
    PartialNull,
    #[error("foreign checkpoint origin")]
    ForeignOrigin,
    #[error("journal_epoch out of range 1..=8388607")]
    EpochRange,
    #[error("non-null stream/watermarks required")]
    RequiredFields,
    #[error("zero or negative position tuple")]
    NonPositivePosition,
}

/// Origin bound into every checkpoint row (dataset + activation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointOrigin {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i8)]
pub enum PositionKind {
    BootstrapBottom = 0,
    Known = 1,
    RestoredMissing = 2,
}

impl PositionKind {
    pub fn from_code(code: u8) -> Result<Self, CheckpointError> {
        match code {
            0 => Ok(Self::BootstrapBottom),
            1 => Ok(Self::Known),
            2 => Ok(Self::RestoredMissing),
            other => Err(CheckpointError::UnknownTag(other)),
        }
    }

    pub const fn as_code(self) -> i8 {
        self as i8
    }
}

impl From<PositionKind> for i8 {
    fn from(value: PositionKind) -> Self {
        value as i8
    }
}

/// Validated checkpoint projection ready for RowBinary INSERT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestCheckpoint {
    pub origin: CheckpointOrigin,
    pub stream: String,
    pub journal_epoch: u32,
    pub position_kind: PositionKind,
    pub journal_txid: Option<u64>,
    pub journal_seq: Option<i64>,
    pub accepted_at: Option<DateTime<Utc>>,
    pub processed_until: DateTime<Utc>,
    pub written_at: DateTime<Utc>,
}

impl IngestCheckpoint {
    pub fn bootstrap_bottom(
        origin: CheckpointOrigin,
        stream: impl Into<String>,
        journal_epoch: u32,
        processed_until: DateTime<Utc>,
        written_at: DateTime<Utc>,
    ) -> Result<Self, CheckpointError> {
        validate_checkpoint(Self {
            origin,
            stream: stream.into(),
            journal_epoch,
            position_kind: PositionKind::BootstrapBottom,
            journal_txid: None,
            journal_seq: None,
            accepted_at: None,
            processed_until,
            written_at,
        })
    }

    pub fn known(
        origin: CheckpointOrigin,
        stream: impl Into<String>,
        journal_epoch: u32,
        position: (u64, i64),
        accepted_at: DateTime<Utc>,
        watermarks: (DateTime<Utc>, DateTime<Utc>),
    ) -> Result<Self, CheckpointError> {
        let (journal_txid, journal_seq) = position;
        let (processed_until, written_at) = watermarks;
        validate_checkpoint(Self {
            origin,
            stream: stream.into(),
            journal_epoch,
            position_kind: PositionKind::Known,
            journal_txid: Some(journal_txid),
            journal_seq: Some(journal_seq),
            accepted_at: Some(accepted_at),
            processed_until,
            written_at,
        })
    }

    pub fn restored_missing(
        origin: CheckpointOrigin,
        stream: impl Into<String>,
        journal_epoch: u32,
        position: (u64, i64),
        watermarks: (DateTime<Utc>, DateTime<Utc>),
    ) -> Result<Self, CheckpointError> {
        let (journal_txid, journal_seq) = position;
        let (processed_until, written_at) = watermarks;
        validate_checkpoint(Self {
            origin,
            stream: stream.into(),
            journal_epoch,
            position_kind: PositionKind::RestoredMissing,
            journal_txid: Some(journal_txid),
            journal_seq: Some(journal_seq),
            accepted_at: None,
            processed_until,
            written_at,
        })
    }

    pub fn into_row(self) -> CheckpointRow {
        CheckpointRow {
            dataset_id: self.origin.dataset_id,
            activation_id: self.origin.activation_id,
            stream: self.stream,
            journal_epoch: self.journal_epoch,
            position_kind: self.position_kind,
            journal_txid: self.journal_txid,
            journal_seq: self.journal_seq,
            accepted_at: self.accepted_at,
            processed_until: self.processed_until,
            written_at: self.written_at,
        }
    }
}

/// RowBinary row matching `ingest_checkpoint` DDL (3-01).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Row)]
pub struct CheckpointRow {
    #[serde(with = "clickhouse::serde::uuid")]
    pub dataset_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub activation_id: Uuid,
    pub stream: String,
    pub journal_epoch: u32,
    #[serde(serialize_with = "ser_kind", deserialize_with = "de_kind")]
    pub position_kind: PositionKind,
    pub journal_txid: Option<u64>,
    pub journal_seq: Option<i64>,
    #[serde(
        default,
        with = "clickhouse::serde::chrono::datetime64::micros::option"
    )]
    pub accepted_at: Option<DateTime<Utc>>,
    #[serde(with = "clickhouse::serde::chrono::datetime64::micros")]
    pub processed_until: DateTime<Utc>,
    #[serde(with = "clickhouse::serde::chrono::datetime64::micros")]
    pub written_at: DateTime<Utc>,
}

impl CheckpointRow {
    pub fn into_checkpoint(
        self,
        expected_origin: CheckpointOrigin,
    ) -> Result<IngestCheckpoint, CheckpointError> {
        let origin = CheckpointOrigin {
            dataset_id: self.dataset_id,
            activation_id: self.activation_id,
        };
        if origin != expected_origin {
            return Err(CheckpointError::ForeignOrigin);
        }
        if self.journal_txid.is_some() != self.journal_seq.is_some() {
            return Err(CheckpointError::PartialNull);
        }
        validate_checkpoint(IngestCheckpoint {
            origin,
            stream: self.stream,
            journal_epoch: self.journal_epoch,
            position_kind: self.position_kind,
            journal_txid: self.journal_txid,
            journal_seq: self.journal_seq,
            accepted_at: self.accepted_at,
            processed_until: self.processed_until,
            written_at: self.written_at,
        })
    }
}

pub fn validate_checkpoint(
    checkpoint: IngestCheckpoint,
) -> Result<IngestCheckpoint, CheckpointError> {
    if checkpoint.stream.is_empty() {
        return Err(CheckpointError::RequiredFields);
    }
    if !(1..=8_388_607).contains(&checkpoint.journal_epoch) {
        return Err(CheckpointError::EpochRange);
    }
    let ok = match checkpoint.position_kind {
        PositionKind::BootstrapBottom => {
            checkpoint.journal_txid.is_none()
                && checkpoint.journal_seq.is_none()
                && checkpoint.accepted_at.is_none()
        }
        PositionKind::Known => match (
            checkpoint.journal_txid,
            checkpoint.journal_seq,
            checkpoint.accepted_at,
        ) {
            (Some(txid), Some(seq), Some(_)) if txid > 0 && seq > 0 => true,
            (Some(_), Some(_), Some(_)) => return Err(CheckpointError::NonPositivePosition),
            (None, None, _) | (Some(_), None, _) | (None, Some(_), _) => {
                return Err(CheckpointError::PartialNull);
            }
            _ => false,
        },
        PositionKind::RestoredMissing => {
            match (
                checkpoint.journal_txid,
                checkpoint.journal_seq,
                checkpoint.accepted_at,
            ) {
                (Some(txid), Some(seq), None) if txid > 0 && seq > 0 => true,
                (Some(_), Some(_), None) => return Err(CheckpointError::NonPositivePosition),
                (None, None, _) | (Some(_), None, _) | (None, Some(_), _) => {
                    return Err(CheckpointError::PartialNull);
                }
                _ => false,
            }
        }
    };
    if !ok {
        return Err(CheckpointError::TagNullInvariant);
    }
    Ok(checkpoint)
}

fn ser_kind<S: serde::Serializer>(value: &PositionKind, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_i8(value.as_code())
}

fn de_kind<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<PositionKind, D::Error> {
    let code = i8::deserialize(deserializer)?;
    PositionKind::from_code(code as u8).map_err(serde::de::Error::custom)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn origin() -> CheckpointOrigin {
        CheckpointOrigin {
            dataset_id: Uuid::from_u128(10),
            activation_id: Uuid::from_u128(20),
        }
    }

    fn ts(hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 11, hour, 0, 0).unwrap()
    }

    #[test]
    fn bootstrap_bottom_all_null_tuple() {
        let checkpoint =
            IngestCheckpoint::bootstrap_bottom(origin(), "main", 1, ts(1), ts(1)).unwrap();
        assert_eq!(checkpoint.position_kind, PositionKind::BootstrapBottom);
        assert!(checkpoint.journal_txid.is_none());
        assert!(checkpoint.accepted_at.is_none());
    }

    #[test]
    fn known_requires_positive_pair_and_timestamp() {
        assert!(
            IngestCheckpoint::known(origin(), "main", 1, (101, 101), ts(2), (ts(1), ts(1))).is_ok()
        );
        assert_eq!(
            IngestCheckpoint::known(origin(), "main", 1, (0, 101), ts(2), (ts(1), ts(1))),
            Err(CheckpointError::NonPositivePosition)
        );
    }

    #[test]
    fn restored_missing_keeps_null_accepted_at() {
        let checkpoint =
            IngestCheckpoint::restored_missing(origin(), "main", 1, (50, 50), (ts(1), ts(1)))
                .unwrap();
        assert!(checkpoint.accepted_at.is_none());
        assert_eq!(checkpoint.journal_seq, Some(50));
    }

    #[test]
    fn reject_partial_null_and_unknown_tag() {
        let err = validate_checkpoint(IngestCheckpoint {
            origin: origin(),
            stream: "main".into(),
            journal_epoch: 1,
            position_kind: PositionKind::Known,
            journal_txid: Some(10),
            journal_seq: None,
            accepted_at: Some(ts(1)),
            processed_until: ts(1),
            written_at: ts(1),
        });
        assert_eq!(err, Err(CheckpointError::PartialNull));
        assert_eq!(
            PositionKind::from_code(9),
            Err(CheckpointError::UnknownTag(9))
        );
    }

    #[test]
    fn foreign_origin_rejected_on_decode() {
        let row = IngestCheckpoint::known(origin(), "main", 1, (101, 101), ts(2), (ts(1), ts(1)))
            .unwrap()
            .into_row();
        let foreign = CheckpointOrigin {
            dataset_id: Uuid::from_u128(99),
            activation_id: origin().activation_id,
        };
        assert_eq!(
            row.into_checkpoint(foreign),
            Err(CheckpointError::ForeignOrigin)
        );
    }

    #[test]
    fn roundtrip_row_preserves_all_tags() {
        let cases = [
            IngestCheckpoint::bootstrap_bottom(origin(), "main", 1, ts(1), ts(1)).unwrap(),
            IngestCheckpoint::known(origin(), "main", 1, (101, 101), ts(2), (ts(1), ts(1)))
                .unwrap(),
            IngestCheckpoint::restored_missing(origin(), "main", 1, (50, 50), (ts(1), ts(1)))
                .unwrap(),
        ];
        for checkpoint in cases {
            let again = checkpoint
                .clone()
                .into_row()
                .into_checkpoint(origin())
                .unwrap();
            assert_eq!(again, checkpoint);
        }
    }

    /// Offline RowBinary encode → decode → equal (no ClickHouse / no network).
    #[test]
    fn checkpoint_rowbinary_bytes_roundtrip() {
        let cases = [
            IngestCheckpoint::bootstrap_bottom(origin(), "main", 1, ts(1), ts(1)).unwrap(),
            IngestCheckpoint::known(origin(), "main", 1, (101, 101), ts(2), (ts(1), ts(1)))
                .unwrap(),
            IngestCheckpoint::restored_missing(origin(), "main", 1, (50, 50), (ts(1), ts(1)))
                .unwrap(),
        ];
        for checkpoint in cases {
            let row = checkpoint.clone().into_row();
            let bytes = crate::rowbinary::encode(&row).expect("encode");
            let decoded: CheckpointRow = crate::rowbinary::decode_owned(&bytes).expect("decode");
            assert_eq!(decoded, row);
            assert_eq!(
                crate::rowbinary::encode(&decoded).expect("re-encode"),
                bytes
            );
            assert_eq!(decoded.into_checkpoint(origin()).unwrap(), checkpoint);
        }
    }
}

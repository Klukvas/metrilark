//! Two independent reads of a live journal. Retain the first read with the
//! operation. Do not recapture it after a failed comparison on resume.
use super::{Closed, Cursor, Marker, Origin, session::committed_for, sql};
use crate::journal_readback::derived_uuid;
use metrilark_metering::{NotApplicable, OrganizationScope, OriginIdentity, WindowConsistency};
use sqlx::postgres::PgConnectOptions;
use uuid::Uuid;
mod hours;

/// Only a successful source read can mint a baseline. No public constructor
/// or deserialization from an operator-supplied status document.
#[derive(Clone, Debug)]
pub struct LiveBaseline {
    restore: Uuid,
    floor: Cursor,
    previous_operation: Option<Uuid>,
    prior_seed: Option<Marker>,
}

/// A separate read-only session also works after the live sampler resumes.
/// It neither acquires the writer lock nor reuses a stale transaction.
pub(super) async fn observe(options: &PgConnectOptions) -> Result<sql::State, Closed> {
    let mut connection = super::super::leader::connect(options)
        .await
        .map_err(|_| Closed::Session)?;
    sql::begin_read(&mut connection).await?;
    let state = sql::state(&mut connection).await?;
    super::super::sql::commit(&mut connection)
        .await
        .map_err(|_| Closed::Database)?;
    Ok(state)
}

impl LiveBaseline {
    /// The saved pre-admission observation must cover exactly the held
    /// first-generation body. A later successful confirm may be ahead.
    pub fn first_generation_at(&self, cut: Cursor) -> bool {
        cut.origin.epoch == 1
            && self.floor == cut
            && self.previous_operation.is_none()
            && self.prior_seed.is_none()
    }

    pub async fn capture(
        options: &PgConnectOptions,
        restore: Uuid,
        expected: Origin,
    ) -> Result<Self, Closed> {
        Self::from_state(restore, expected, observe(options).await?)
    }

    fn from_state(restore: Uuid, expected: Origin, s: sql::State) -> Result<Self, Closed> {
        expected.validate()?;
        s.cursor.validate()?;
        if restore.is_nil()
            || !s.active
            || s.meta != expected
            || s.cursor.origin != expected
            || s.operation_id == Some(restore)
            || s.operation_id.is_some_and(|id| id.is_nil())
        {
            return Err(Closed::Provenance);
        }
        let prior_seed = if expected.epoch == 1 {
            if s.phase.is_some() || s.marker.is_some() || s.seeded_epoch.is_some() {
                return Err(Closed::Conflict);
            }
            None
        } else {
            let previous = s.operation_id.ok_or(Closed::Partial)?;
            Some(committed_for(previous, expected, &s)?.clone())
        };
        Ok(Self {
            restore,
            floor: s.cursor,
            previous_operation: s.operation_id,
            prior_seed,
        })
    }

    // Bootstrap has no previous allocator operation. Retain the observation
    // from the very transaction that checked the held source.
    pub(super) fn first_observation(
        restore: Uuid,
        expected: Origin,
        state: sql::State,
    ) -> Result<Self, Closed> {
        if expected.epoch != 1 || state.operation_id.is_some() {
            return Err(Closed::Provenance);
        }
        Self::from_state(restore, expected, state)
    }

    // Only the expected identifier. It cannot replace the original read.
    pub(super) fn first_reference(restore: Uuid, cut: Cursor) -> Result<Uuid, Closed> {
        let bytes = serde_json::to_string(&(restore, cut, None::<Uuid>, None::<Marker>))
            .map_err(|_| Closed::Envelope)?;
        Ok(derived_uuid("metrilark-live-window-v1", &[&bytes]))
    }

    /// The reference identifies the original read, not the advancing cursor
    /// on a subsequent read. The surrounding operation pins this reference.
    pub fn receipt_id(&self) -> Result<Uuid, Closed> {
        let status = self.checkpoint()?;
        Ok(derived_uuid("metrilark-live-window-v1", &[&status]))
    }

    /// Retain the exact initial status with the actor. Store its receipt
    /// separately in the restore operation, never with caller-supplied data.
    pub fn checkpoint(&self) -> Result<String, Closed> {
        serde_json::to_string(&(
            self.restore,
            self.floor,
            self.previous_operation,
            &self.prior_seed,
        ))
        .map_err(|_| Closed::Envelope)
    }

    /// Restore the first observation only from the independently pinned bytes.
    /// The caller still needs a fresh confirm() before use.
    pub fn resume(
        bytes: &[u8],
        restore: Uuid,
        expected: Origin,
        pin: Uuid,
    ) -> Result<Self, Closed> {
        if bytes.len() > 8192 || pin.is_nil() {
            return Err(Closed::Envelope);
        }
        let (id, floor, previous, prior): (Uuid, Cursor, Option<Uuid>, Option<Marker>) =
            serde_json::from_slice(bytes).map_err(|_| Closed::Envelope)?;
        let state = sql::State {
            cursor: floor,
            meta: floor.origin,
            active: true,
            operation_id: previous,
            seeded_epoch: prior.as_ref().map(|seed| seed.target.epoch),
            phase: prior.as_ref().map(|_| "verified".to_owned()),
            marker: prior,
        };
        let baseline = Self::from_state(restore, expected, state)?;
        if id != restore
            || baseline.checkpoint()?.as_bytes() != bytes
            || baseline.receipt_id()? != pin
        {
            return Err(Closed::Conflict);
        }
        Ok(baseline)
    }

    pub async fn confirm(
        &self,
        options: &PgConnectOptions,
        restore: Uuid,
        expected: Origin,
        pin: Uuid,
    ) -> Result<WindowConsistency, Closed> {
        if self.restore != restore || self.floor.origin != expected || self.receipt_id()? != pin {
            return Err(Closed::Conflict);
        }
        self.compare(observe(options).await?)
    }

    fn compare(&self, state: sql::State) -> Result<WindowConsistency, Closed> {
        let expected = self.floor.origin;
        let current = Self::from_state(self.restore, expected, state)?;
        if current.previous_operation != self.previous_operation
            || current.prior_seed != self.prior_seed
            || current.floor.position < self.floor.position
        {
            return Err(Closed::SourceChanged);
        }
        Ok(WindowConsistency::NotApplicable(NotApplicable {
            restore_operation_id: self.restore,
            status_receipt_id: self.receipt_id()?,
            active: OriginIdentity {
                dataset_id: expected.dataset_id,
                activation_id: expected.activation_id,
                epoch: expected.epoch,
            },
            source_identity_matches: true,
            current_identity_matches: true,
            no_new_seed_operation: true,
            organization_scope: OrganizationScope::All,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::super::Position;
    use super::*;

    fn state(epoch: i32) -> sql::State {
        let meta = Origin {
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(2),
            epoch,
        };
        let cursor = Cursor {
            origin: meta,
            position: Some(Position { txid: 100, seq: 4 }),
        };
        let marker = (epoch > 1).then_some(Marker {
            operation_id: Uuid::from_u128(7),
            target: meta,
            source_sha256: [1; 32],
            input_sha256: [2; 32],
            cut: cursor,
            ledger_final_receipt_id: Uuid::from_u128(8),
            verified: true,
        });
        sql::State {
            cursor,
            meta,
            active: true,
            operation_id: marker.as_ref().map(|m| m.operation_id),
            seeded_epoch: marker.as_ref().map(|_| epoch),
            phase: marker.as_ref().map(|_| "verified".into()),
            marker,
        }
    }

    #[test]
    fn only_a_stable_live_activation_can_skip_the_seed_check() {
        let restore = Uuid::from_u128(20);
        for epoch in [1, 2] {
            let first = state(epoch);
            let source = LiveBaseline::from_state(restore, first.meta, first).unwrap();
            let pin = source.receipt_id().unwrap();
            let bytes = source.checkpoint().unwrap();
            let origin = source.floor.origin;
            let source = LiveBaseline::resume(bytes.as_bytes(), restore, origin, pin).unwrap();
            for wrong in [
                format!("{bytes} "),
                bytes.replace("100", "99"),
                bytes[..bytes.len() - 1].to_owned(),
                "x".repeat(8193),
            ] {
                assert!(LiveBaseline::resume(wrong.as_bytes(), restore, origin, pin).is_err());
            }
            assert!(
                LiveBaseline::resume(bytes.as_bytes(), restore, origin, Uuid::new_v4()).is_err()
            );
            assert!(LiveBaseline::resume(bytes.as_bytes(), Uuid::new_v4(), origin, pin).is_err());
            assert!(LiveBaseline::resume(bytes.as_bytes(), restore, state(3).meta, pin).is_err());
            for change in 0..10 {
                let mut next = state(epoch);
                match change {
                    0 => next.active = false,
                    1 => next.cursor.position = None,
                    2 => next.meta.activation_id = Uuid::new_v4(),
                    3 => next.operation_id = Some(restore),
                    4 => next.phase = Some("held_old_source".into()),
                    5 => next.operation_id = Some(Uuid::new_v4()),
                    6 => next.seeded_epoch = Some(3),
                    7 => next.cursor.origin.dataset_id = Uuid::new_v4(),
                    8 => next.cursor.position = Some(Position { txid: 101, seq: 5 }),
                    _ => (),
                }
                let result = source.compare(next);
                if change < 8 {
                    assert!(result.is_err(), "epoch {epoch}, case {change}");
                } else {
                    assert!(
                        matches!(result,Ok(WindowConsistency::NotApplicable(n)) if n.status_receipt_id==pin)
                    );
                }
            }
        }
        let prior = state(2);
        let source = LiveBaseline::from_state(restore, prior.meta, prior).unwrap();
        let mut next = state(2);
        next.marker.as_mut().unwrap().input_sha256[0] ^= 1;
        assert_eq!(source.compare(next), Err(Closed::SourceChanged));
    }
}

//! The shared restore core of 4-07 (ADR-0001 §4а, §8; ADR-0008 п. 14): the
//! steps promote, PITR and restore run in the same order whatever the case.
//! No SQL here: the steps run through traits that `restore::journal`
//! implements as the actual `failover` login, and tests implement with fakes.
//! S13 adds the slot host record transitions and the idempotent allocator;
//! S14 the local promote actor, the rejoin of a retired slot and the
//! restore matrix; S15 the seed steps (`seed`); S17 the step-9 adjudication
//! (`ordinary`, `adjudication`) and the verify-15 hourly proof.

pub mod adjudication;
pub mod allocator;
pub mod cut_file;
pub mod cut_rows;
pub mod host_record;
pub mod hourly_evidence;
pub mod matrix;
pub mod ordinary;
pub mod promote_actor;
pub mod rebase;
pub mod rejoin;
pub mod seed;

pub(crate) fn aligned_hour(hour: chrono::DateTime<chrono::Utc>) -> bool {
    use chrono::Timelike;
    hour.minute() == 0 && hour.second() == 0 && hour.nanosecond() == 0
}

/// A carried cursor can belong to any earlier epoch. Zero is never a position.
pub(crate) fn valid_position(position: adjudication::Position, epoch: i32) -> bool {
    (1..=8_388_607).contains(&epoch)
        && position.txid > 0
        && position.txid <= i64::MAX as u64
        && (1..=i64::from(epoch) * (1_i64 << 40)).contains(&position.seq)
}

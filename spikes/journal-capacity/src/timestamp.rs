//! Binary timestamptz binds keep partition bounds visible to custom planning.
use sqlx::{
    Postgres, Type,
    encode::IsNull,
    postgres::{PgArgumentBuffer, PgTypeInfo},
};

#[derive(Clone, Copy)]
pub struct Timestamp(pub i64);

impl Type<Postgres> for Timestamp {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_name("timestamptz")
    }
}

impl<'q> sqlx::Encode<'q, Postgres> for Timestamp {
    fn encode_by_ref(
        &self,
        buffer: &mut PgArgumentBuffer,
    ) -> Result<IsNull, sqlx::error::BoxDynError> {
        let pg_epoch_us = self
            .0
            .checked_sub(946_684_800_000_000)
            .ok_or("timestamp overflow")?;
        buffer.extend_from_slice(&pg_epoch_us.to_be_bytes());
        Ok(IsNull::No)
    }
    fn size_hint(&self) -> usize {
        8
    }
}

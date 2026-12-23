//! First capture only. A replay must read the previously sealed pair.
//! Never reconstruct an old cut from today's counters after advancement.
use super::{LiveBaseline, WindowConsistency, sql};
use crate::budget_sampler::{
    leader,
    seed::{
        ArtifactKind, Binding, Closed, Cursor, OrganizationScope, QuotaKey, capture::retained_hours,
    },
};
use sqlx::postgres::PgConnectOptions;
use std::collections::BTreeMap;
use uuid::Uuid;

impl LiveBaseline {
    /// The caller independently retains the original status, cut and scope.
    /// Both the counters and the proof refer to one read-only snapshot.
    pub async fn read_exact_hours(
        &self,
        options: &PgConnectOptions,
        binding: &Binding,
        cut: Cursor,
        pin: Uuid,
    ) -> Result<(BTreeMap<QuotaKey, i64>, WindowConsistency), Closed> {
        binding.validate()?;
        cut.validate()?;
        if binding.kind != ArtifactKind::SeedVerification
            || binding.scope.organization != OrganizationScope::All
            || binding.operation_id != self.restore
            || binding.target != cut.origin
            || cut.position.is_none_or(|p| p.txid > i64::MAX as u64)
            || !self.first_generation_at(cut)
            || self.receipt_id()? != pin
        {
            return Err(Closed::Provenance);
        }
        let mut connection = leader::connect(options)
            .await
            .map_err(|_| Closed::Session)?;
        let (_, _, clock) = sql::begin_read(&mut connection).await?;
        let state = sql::state(&mut connection).await?;
        if state.cursor != cut {
            return Err(Closed::SourceChanged);
        }
        let status = self.compare(state)?;
        if !retained_hours(&binding.scope, clock) {
            return Err(Closed::Coverage);
        }
        let mut counts = BTreeMap::new();
        loop {
            let after = counts.last_key_value().map(|(key, _)| key);
            let page = sql::quota_page(&mut connection, &binding.scope, after).await?;
            if page.is_empty() {
                break;
            }
            for row in page {
                if row.count < 0
                    || !binding.scope.contains(&row.key)
                    || counts
                        .last_key_value()
                        .is_some_and(|(key, _)| key >= &row.key)
                {
                    return Err(Closed::Coverage);
                }
                // Same bound as the original gap evidence.
                if counts.len() >= 20_000 {
                    return Err(Closed::Cap);
                }
                counts.insert(row.key, row.count);
            }
        }
        crate::budget_sampler::sql::commit(&mut connection)
            .await
            .map_err(|_| Closed::Database)?;
        Ok((counts, status))
    }
}

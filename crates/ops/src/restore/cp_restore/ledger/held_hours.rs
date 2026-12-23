//! Both the original gap calculation and the later hourly audit use the
//! journal's full counts. Only the gap calculation subtracts retained rows.
use super::{
    BeforeArchive, Closed, GapKey, HourlyRow, Operation, ReceiptRef, SeedStore, bill_class_text,
    env_kind_text, seed, source_class_text,
};
use std::collections::BTreeMap;

type Totals = BTreeMap<seed::QuotaKey, i64>;
type Overlap = BTreeMap<GapKey, i64>;

pub(super) fn project(raw: Totals, retained: &Totals) -> Result<(Vec<HourlyRow>, Overlap), Closed> {
    let mut overlap = BTreeMap::new();
    let mut counts = BTreeMap::new();
    for (k, n) in raw {
        let key = GapKey {
            organization_id: k.organization_id,
            project_id: k.project_id,
            env_kind: env_kind_text(k.env_kind).ok_or(Closed::Dimensions)?.into(),
            source_class: source_class_text(k.source_class)
                .ok_or(Closed::Dimensions)?
                .into(),
            hour_utc: k.hour,
        };
        let row = counts.entry(key.clone()).or_insert_with(|| HourlyRow {
            organization_id: k.organization_id,
            project_id: k.project_id,
            env_kind: key.env_kind.clone(),
            source_class: key.source_class.clone(),
            hour_utc: k.hour,
            billable: 0,
            diagnostic: 0,
        });
        match bill_class_text(k.bill_class) {
            Some("billable") => {
                row.billable = n;
                if let Some(&v) = retained.get(&k) {
                    overlap.insert(key, v);
                }
            }
            Some("diagnostic") => row.diagnostic = n,
            Some("bot") => {}
            _ => return Err(Closed::Dimensions),
        }
    }
    Ok((counts.into_values().collect(), overlap))
}

pub(crate) fn project_hours(counts: Totals) -> Result<Vec<HourlyRow>, Closed> {
    project(counts, &Totals::new()).map(|(rows, _)| rows)
}

/// The operation and pin must come from the independent restore record.
/// Replay the original files including the first-hour overlap. Neither
/// post-archive actuals nor the subsequent correction set supply hours.
pub(crate) fn original_hours(
    store: &SeedStore,
    op: &Operation,
    pin: ReceiptRef,
) -> Result<Vec<HourlyRow>, Closed> {
    let (_, _, input) = BeforeArchive::reopen_inputs(store, op, pin)?;
    if input.cursor != op.source.frozen_cut
        || input.cursor.origin != op.target
        || op.target.epoch != 1
        || op.scope.organization != seed::OrganizationScope::All
        || op.source.hourly_body.is_some()
        || op.source.prior_input_body.is_some()
    {
        return Err(Closed::Provenance);
    }
    let (rows, _) = project(input.counts, &input.retained)?;
    Ok(rows)
}

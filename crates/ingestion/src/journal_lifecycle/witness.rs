//! The SQL witness verdict (inventory-only `pg_stat_file`) per phase. It is
//! independent of the native stat: both must pass for a phase record `pass`.
use crate::journal_readback::ActorPhase;

/// One saved inventory item as the export returns it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedItem {
    pub item_no: i64,
    pub main_segment_zero: bool,
    pub size_bytes: i64,
}

/// `observed`: (item_no, present, size) rows of `journal.readback_sql_witness`.
pub fn classify(
    phase: ActorPhase,
    saved: &[SavedItem],
    observed: &[(i64, bool, Option<i64>)],
) -> Result<(), &'static str> {
    if saved.is_empty() || saved.len() != observed.len() {
        return Err("sql_witness_count");
    }
    for (item, (item_no, present, size)) in saved.iter().zip(observed) {
        if item.item_no != *item_no {
            return Err("sql_witness_order");
        }
        let ok = match phase {
            ActorPhase::PreDrop => *present && *size == Some(item.size_bytes),
            ActorPhase::Primary => !present || (item.main_segment_zero && *size == Some(0)),
            ActorPhase::Standby => !present,
            ActorPhase::Tombstone => true,
        };
        if !ok {
            return Err(match phase {
                ActorPhase::PreDrop => "sql_witness_incomplete",
                _ => "sql_witness_file_remains",
            });
        }
    }
    Ok(())
}

/// Main segment 0 tombstones still present (same order/count rules as `classify`).
pub fn present_tombstones(
    saved: &[SavedItem],
    observed: &[(i64, bool, Option<i64>)],
) -> Result<usize, &'static str> {
    if saved.is_empty() || saved.len() != observed.len() {
        return Err("sql_witness_count");
    }
    saved
        .iter()
        .zip(observed)
        .try_fold(0, |count, (item, (item_no, present, _))| {
            if item.item_no != *item_no {
                return Err("sql_witness_order");
            }
            Ok(count + usize::from(item.main_segment_zero && *present))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn present_tombstones_counts_main_segment_zero_only() {
        let s = saved();
        assert_eq!(
            present_tombstones(&s, &[(1, true, Some(0)), (2, true, Some(0))]),
            Ok(1)
        );
        assert_eq!(
            present_tombstones(&s, &[(1, false, None), (2, false, None)]),
            Ok(0)
        );
        assert_eq!(
            present_tombstones(&s, &[(2, true, None), (1, true, None)]),
            Err("sql_witness_order")
        );
        assert_eq!(
            present_tombstones(&s, &[(1, true, None)]),
            Err("sql_witness_count")
        );
    }

    fn saved() -> Vec<SavedItem> {
        vec![
            SavedItem {
                item_no: 1,
                main_segment_zero: true,
                size_bytes: 65536,
            },
            SavedItem {
                item_no: 2,
                main_segment_zero: false,
                size_bytes: 24576,
            },
        ]
    }

    #[test]
    fn phases_of_the_sql_witness() {
        let s = saved();
        assert_eq!(
            classify(
                ActorPhase::PreDrop,
                &s,
                &[(1, true, Some(65536)), (2, true, Some(24576))]
            ),
            Ok(())
        );
        assert_eq!(
            classify(
                ActorPhase::PreDrop,
                &s,
                &[(1, true, Some(65536)), (2, false, None)]
            ),
            Err("sql_witness_incomplete")
        );
        assert_eq!(
            classify(
                ActorPhase::Primary,
                &s,
                &[(1, true, Some(0)), (2, false, None)]
            ),
            Ok(())
        );
        assert_eq!(
            classify(
                ActorPhase::Primary,
                &s,
                &[(1, true, Some(8192)), (2, false, None)]
            ),
            Err("sql_witness_file_remains")
        );
        assert_eq!(
            classify(
                ActorPhase::Primary,
                &s,
                &[(1, false, None), (2, true, Some(0))]
            ),
            Err("sql_witness_file_remains")
        );
        assert_eq!(
            classify(
                ActorPhase::Standby,
                &s,
                &[(1, true, Some(0)), (2, false, None)]
            ),
            Err("sql_witness_file_remains")
        );
        assert_eq!(
            classify(
                ActorPhase::Standby,
                &s,
                &[(1, false, None), (2, false, None)]
            ),
            Ok(())
        );
        assert_eq!(
            classify(ActorPhase::Standby, &s, &[(1, false, None)]),
            Err("sql_witness_count")
        );
        assert_eq!(
            classify(
                ActorPhase::Standby,
                &s,
                &[(2, false, None), (1, false, None)]
            ),
            Err("sql_witness_order")
        );
    }
}

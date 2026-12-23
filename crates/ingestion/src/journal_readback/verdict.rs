//! Pure verdicts of the native actor per phase (ADR-0001 §5 readbacks 2 and 3,
//! S5 council В-2). Inputs are the saved inventory and native observations in
//! the same order; the closed code names the first failure.
use super::argv::ActorPhase;
use super::files::Observation;
use super::inventory::{self, Item, Manifest, RelationKind};
use std::collections::BTreeSet;

/// Relations the actor reads from the catalog itself before DROP.
pub type CatalogSet = BTreeSet<(u32, RelationKind, u32)>;

#[derive(Debug)]
pub struct Inputs<'a> {
    pub manifest: &'a Manifest,
    pub items: &'a [Item],
    pub observations: &'a [Observation],
    /// Files in `base/<db>` named for an inventory relation but not in it.
    pub extra_paths: &'a BTreeSet<String>,
    /// Pre-DROP only: heap/index/TOAST/TOAST index identities from the catalog.
    pub catalog: Option<&'a CatalogSet>,
    /// Standby only: replay reached the post-COMMIT fence.
    pub replay_reached: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub passed: bool,
    pub code: &'static str,
}

const fn pass(code: &'static str) -> Verdict {
    Verdict { passed: true, code }
}

const fn fail(code: &'static str) -> Verdict {
    Verdict {
        passed: false,
        code,
    }
}

pub fn classify(phase: ActorPhase, inputs: &Inputs<'_>) -> Verdict {
    if inputs.observations.len() != inputs.items.len() {
        return fail("observation_count");
    }
    match phase {
        ActorPhase::PreDrop => pre_drop(inputs),
        ActorPhase::Primary => after_drop(inputs, true),
        ActorPhase::Standby if !inputs.replay_reached => fail("replay_behind"),
        ActorPhase::Standby => after_drop(inputs, false),
        ActorPhase::Tombstone => tombstones(inputs),
    }
}

fn pre_drop(inputs: &Inputs<'_>) -> Verdict {
    let Some(catalog) = inputs.catalog else {
        return fail("catalog_missing");
    };
    let saved: CatalogSet = inputs
        .items
        .iter()
        .map(|item| (item.relation_oid, item.kind, item.relfilenode))
        .collect();
    if &saved != catalog {
        return fail("catalog_mismatch");
    }
    if !inputs.extra_paths.is_empty() {
        return fail("inventory_incomplete");
    }
    for (item, observation) in inputs.items.iter().zip(inputs.observations) {
        match observation {
            Observation::Absent => return fail("inventory_path_missing"),
            Observation::NotRegular => return fail("path_not_regular"),
            Observation::File { size, .. } => {
                if i64::try_from(*size).ok() != Some(item.size_bytes) {
                    return fail("size_mismatch");
                }
            }
        }
    }
    let observed = |item: &Item| {
        let index = inputs
            .items
            .iter()
            .position(|candidate| candidate == item)?;
        inputs.observations.get(index)?.size_blocks()
    };
    match inventory::main_fork_rule(inputs.manifest, inputs.items, observed) {
        Ok(()) => pass("complete"),
        Err(code) => fail(code),
    }
}

fn after_drop(inputs: &Inputs<'_>, primary: bool) -> Verdict {
    for (item, observation) in inputs.items.iter().zip(inputs.observations) {
        match observation {
            Observation::Absent => {}
            Observation::NotRegular => return fail("path_not_regular"),
            Observation::File { size, blocks, .. } => {
                if !(primary && item.is_main_segment_zero()) {
                    return fail(if *size > 0 {
                        "orphan_file"
                    } else {
                        "file_remains"
                    });
                }
                if *size > 0 {
                    return fail("tombstone_bytes");
                }
                if *blocks > 0 {
                    return fail("tombstone_blocks");
                }
            }
        }
    }
    if !inputs.extra_paths.is_empty() {
        return fail("orphan_path");
    }
    pass(if primary { "released" } else { "absent" })
}

fn tombstones(inputs: &Inputs<'_>) -> Verdict {
    let remaining = inputs
        .observations
        .iter()
        .any(|observation| matches!(observation, Observation::File { .. }));
    pass(if remaining {
        "tombstones_present"
    } else {
        "tombstones_gone"
    })
}

#[cfg(test)]
mod tests;

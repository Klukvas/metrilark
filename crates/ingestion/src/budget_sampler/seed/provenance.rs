//! Preserve exact folded seed keys and the complete previous verified input body.
use super::{
    ArtifactKind, Closed, Marker, Operation, Record, SeedSink, input::validate_input,
    stream::Replay,
};
use std::collections::{BTreeSet, VecDeque};

pub(crate) async fn prior_seed(
    sink: &mut impl SeedSink,
    operation: &Operation,
    marker: &Marker,
) -> Result<VecDeque<Record>, Closed> {
    let input = operation
        .source
        .prior_input_body
        .as_ref()
        .ok_or(Closed::Partial)?;
    if !marker.verified
        || marker.target.epoch >= operation.target.epoch
        || marker.target.dataset_id != operation.target.dataset_id
        || marker.operation_id == operation.operation_id
        || input.envelope.binding.kind != ArtifactKind::SeedInput
        || input.envelope.binding.operation_id != marker.operation_id
        || input.envelope.binding.target != marker.target
        || input.envelope.sha256 != marker.input_sha256
        || input.envelope.cursor != marker.cut
    {
        return Err(Closed::Provenance);
    }
    let mut replay = Replay::new(input.clone())?;
    let mut header = None;
    let mut keys = BTreeSet::new();
    while let Some(page) = replay.page(sink).await? {
        for record in page {
            match record {
                Record::Input {
                    operation, source, ..
                } if header.is_none() => {
                    header = Some((operation, source));
                }
                Record::Ledger { row } => {
                    if operation.scope.contains(&row.quota.key) {
                        keys.insert(row.quota.key);
                    }
                    if keys.len() > 20_000 {
                        return Err(Closed::Cap);
                    }
                }
                _ => {}
            }
        }
    }
    let (old_operation, old_source) = header.ok_or(Closed::Partial)?;
    old_operation.validate()?;
    let mut verified = validate_input(sink, &old_operation, &old_source, input).await?;
    verified.verified = true;
    if verified != *marker {
        return Err(Closed::Provenance);
    }
    let mut records = VecDeque::new();
    records.push_back(Record::PriorSeed {
        marker: marker.clone(),
        input: input.clone(),
    });
    records.extend(keys.into_iter().map(|key| Record::FoldedKey { key }));
    Ok(records)
}

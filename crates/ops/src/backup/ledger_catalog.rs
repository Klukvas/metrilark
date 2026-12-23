//! An unfinished scheduled run is normal. A vanished completion is not.
//! Check both original history and current visibility before skipping a start.
use super::{ManifestHistory, ManifestSink, Store, done_key, original, valid_backup_id};
use crate::backup::{manifest::StartManifest, write::validate_start};
use std::collections::BTreeMap;

const INVALID: &str = "ledger_catalog_unconfirmed";
#[derive(Default)]
struct Pair<'a> {
    start: Option<&'a str>,
    done: bool,
}

pub(in crate::backup) async fn check(
    sink: &(impl ManifestHistory + ManifestSink),
    keys: &[String],
) -> Result<(), &'static str> {
    let mut pairs = BTreeMap::<&str, Pair<'_>>::new();
    for key in keys {
        let name = key.strip_prefix("manifests/ledger/").ok_or(INVALID)?;
        if let Some(id) = name.strip_suffix(".start.json") {
            if !valid_backup_id(id) || pairs.entry(id).or_default().start.replace(key).is_some() {
                return Err(INVALID);
            }
        } else if let Some(id) = name.strip_suffix(".done.json") {
            if !valid_backup_id(id)
                || std::mem::replace(&mut pairs.entry(id).or_default().done, true)
            {
                return Err(INVALID);
            }
        } else {
            return Err(INVALID);
        }
    }
    for (id, pair) in pairs {
        let key = pair.start.ok_or(INVALID)?;
        if pair.done {
            continue;
        }
        let body = original(sink, key.to_owned()).await.map_err(|_| INVALID)?;
        let start: StartManifest = serde_json::from_slice(&body).map_err(|_| INVALID)?;
        validate_start(&start).map_err(|_| INVALID)?;
        if start.store != Store::Ledger
            || start.backup_id != id
            || serde_json::to_vec(&start).map_err(|_| INVALID)? != body
        {
            return Err(INVALID);
        }
        let done = done_key(Store::Ledger, id);
        if sink
            .first_version(&done)
            .await
            .map_err(|_| INVALID)?
            .is_some()
            || sink.current(&done).await.map_err(|_| INVALID)?.is_some()
        {
            return Err(INVALID);
        }
    }
    Ok(())
}

//! Step 12 records a prefix while holding the journal leader, then appends
//! the result. Both reads of a pair and the committing writer use this
//! grammar. A successful command is not evidence that step 15 passed.
use super::FailoverError;
use chrono::{DateTime, Utc};
use serde_json::Value;

const INVALID: FailoverError = FailoverError("restore_mutation_unconfirmed");
type Checked<T> = Result<T, FailoverError>;

fn done<'a>(step: &'a Value, name: &str) -> Checked<&'a Value> {
    if step["name"] != name
        || step["status"] != "done"
        || step.get("code").is_some()
        || step.get("reason").is_some()
        || !step["details"].is_object()
    {
        return Err(INVALID);
    }
    Ok(&step["details"])
}

fn number(data: &Value, key: &str) -> Checked<u64> {
    data[key].as_u64().ok_or(INVALID)
}

fn instant(data: &Value, key: &str) -> Checked<DateTime<Utc>> {
    data[key]
        .as_str()
        .ok_or(INVALID)?
        .parse()
        .map_err(|_| INVALID)
}

fn registry(row: &Value) -> Checked<u64> {
    let details = done(row, "registry")?;
    let mutations = number(details, "mutations")?;
    let rounds = number(details, "rounds")?;
    // Only the final pass may be clean. Each earlier one issued work.
    if rounds == 0 || (rounds == 1) != (mutations == 0) || mutations < rounds - 1 {
        return Err(INVALID);
    }
    number(details, "key_days_to_rebuild")
}

fn rollback(row: &Value, epoch: u64) -> Checked<()> {
    let data = done(row, "cursor_rollback")?;
    match data["action"].as_str() {
        Some("kept")
            if matches!(data["reason"].as_str(), Some("at_target" | "below_target"))
                && data.as_object().is_some_and(|v| v.len() == 2) =>
        {
            Ok(())
        }
        Some("written") if number(data, "epoch")? == epoch => match data["certificate"].as_str() {
            Some("bootstrap")
                if epoch == 1
                    && data.get("position") == Some(&Value::Null)
                    && data.get("closed_h") == Some(&Value::Null)
                    && data["timestamp_state"] == "bottom" =>
            {
                Ok(())
            }
            Some("processed")
                if matches!(
                    data["timestamp_state"].as_str(),
                    Some("known" | "restored_missing")
                ) =>
            {
                number(data, "closed_h")?;
                if number(&data["position"], "txid")? == 0
                    || data["position"]["seq"].as_i64().ok_or(INVALID)? <= 0
                {
                    return Err(INVALID);
                }
                Ok(())
            }
            _ => Err(INVALID),
        },
        _ => Err(INVALID),
    }
}

fn before(steps: &[Value], resumed: bool, epoch: u64) -> Checked<()> {
    let [load, reg, cursor, tail] = steps else {
        return Err(INVALID);
    };
    if resumed {
        if load["name"] != "load"
            || load["status"] != "skipped"
            || load["reason"] != "not_requested"
            || load.get("code").is_some()
            || load.get("details").is_some()
        {
            return Err(INVALID);
        }
    } else if done(load, "load")?["container"]
        .as_str()
        .is_none_or(|s| s.trim().is_empty())
    {
        return Err(INVALID);
    }
    registry(reg)?;
    rollback(cursor, epoch)?;
    let tail = done(tail, "lost_tail")?;
    if tail["status"] != "not_needed" || tail["reason"] != "journal_unchanged" {
        return Err(INVALID);
    }
    Ok(())
}

fn after(steps: &[Value], until: DateTime<Utc>) -> Checked<()> {
    let [reg, closed, build, again, optimize, verify, final_check] = steps else {
        return Err(INVALID);
    };
    let keys = registry(reg)?;
    let details = done(closed, "closed_days")?;
    let closed = number(details, "closed_before_cut")?;
    let days = number(details, "to_rebuild")?;
    // closed_days is DISTINCT. Several deleted keys can affect the same day.
    if days < closed || days > closed.checked_add(keys).ok_or(INVALID)? || (days == 0 && keys != 0)
    {
        return Err(INVALID);
    }
    for (row, name) in [
        (build, "rebuild"),
        (optimize, "optimize_raw"),
        (verify, "verify_rebuilt"),
    ] {
        if number(done(row, name)?, "days")? != days {
            return Err(INVALID);
        }
    }
    for (row, name) in [
        (again, "replay_after_build"),
        (final_check, "replay_before_audit"),
    ] {
        if instant(done(row, name)?, "processed_until")? != until {
            return Err(INVALID);
        }
    }
    Ok(())
}

pub(super) fn copy(value: &Value) -> &Value {
    &value["sub_steps"][0]["details"]
}

pub(super) fn validate(value: &Value, phase: &str, since: DateTime<Utc>) -> Checked<Value> {
    let steps = value["sub_steps"].as_array().ok_or(INVALID)?;
    let details = done(steps.first().ok_or(INVALID)?, "copy")?;
    instant(details, "freeze_at")?;
    let epoch = number(details, "journal_epoch")?;
    if !(1..=8_388_607).contains(&epoch) || number(details, "clickhouse_migration_version")? == 0 {
        return Err(INVALID);
    }
    for field in ["schema_fingerprint", "manifest_sha256", "checkpoint_sha256"] {
        let text = details[field].as_str().ok_or(INVALID)?;
        if text.len() != 64 || !text.bytes().all(|v| v.is_ascii_hexdigit()) {
            return Err(INVALID);
        }
    }

    let resumed = phase == "before_replay" && value["sub_steps"][1]["name"] == "resume_checkpoint";
    let offset = if phase == "after_replay" || resumed {
        2
    } else {
        1
    };
    let rest = steps.get(offset..).ok_or(INVALID)?;
    if resumed && done(&steps[1], "resume_checkpoint")?["matched"] != true {
        return Err(INVALID);
    }
    let until = if phase == "after_replay" {
        let until = instant(done(&steps[1], "replay")?, "processed_until")?;
        if until < since {
            return Err(INVALID);
        }
        Some(until)
    } else {
        None
    };
    if value["pending"] == true {
        let expected = if until.is_some() {
            "after_replay_pending"
        } else {
            "before_replay_pending"
        };
        if !rest.is_empty() || value["code"] != expected || value["complete"] != false {
            return Err(INVALID);
        }
    } else if value["complete"] == true {
        if value.get("code") != Some(&Value::Null) || value.get("pending").is_some() {
            return Err(INVALID);
        }
        if let Some(until) = until {
            after(rest, until)?;
        } else {
            before(rest, resumed, epoch)?;
        }
    } else {
        let code = value["code"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(INVALID)?;
        if value["complete"] != false
            || value.get("pending").is_some()
            || !rest.iter().any(|e| {
                matches!(e["status"].as_str(), Some("failed" | "refused")) && e["code"] == code
            })
        {
            return Err(INVALID);
        }
    }
    Ok(details.clone())
}

pub(super) fn same_prefix(pending: &Value, result: &Value) -> bool {
    match (
        pending["sub_steps"].as_array(),
        result["sub_steps"].as_array(),
    ) {
        (Some(prefix), Some(all)) => all.starts_with(prefix),
        _ => false,
    }
}

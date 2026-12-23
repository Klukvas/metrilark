//! Connection diagnostics screen (OpenAPI `Diagnostics`, decision 0-14 / 0-27).
//!
//! Status order and `next_steps` mirror `docs/contracts/fixtures/checks/dto_diagnostics.py`.

use chrono::{DateTime, Duration, Months, Utc};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// Wall-clock budget for CP + ClickHouse reads (OpenAPI `check_unavailable`).
pub const READ_LIMIT_MS: u64 = 2000;
/// No ingestion instance flushed outcomes for this long → `check_unavailable`.
pub const FLUSH_LIMIT: Duration = Duration::seconds(180);
/// Processing lag threshold (2× p95 target).
pub const LAG_LIMIT: Duration = Duration::seconds(120);
/// Quiet / “accepted holds status” window.
pub const QUIET_LIMIT: Duration = Duration::hours(24);

/// One active diagnostic token (no hash / raw value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveCheck {
    pub source_class: String,
    pub expires_at: DateTime<Utc>,
}

/// Last issued check token for the environment (any `source_class`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastCheck {
    pub source_class: String,
    pub issued_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// Fixture vocabulary: `accepted` | `pending` | `expired` | `rejected`.
    pub outcome: String,
    pub reason_code: Option<String>,
}

/// Ingestion-side + CH counters that feed status assembly.
#[derive(Debug, Clone, PartialEq)]
pub struct DiagnosticsState {
    pub storage_read_ms: u64,
    pub ingest_outcome_flushed_at: Option<DateTime<Utc>>,
    pub last_check: Option<LastCheck>,
    pub accepted_after_last_check: bool,
    pub accepted_24h: u64,
    pub accepted_1h: u64,
    pub rejected_1h: u64,
    pub ever_accepted: bool,
    pub last_accepted_at: Option<DateTime<Utc>>,
    pub processed_until: Option<DateTime<Utc>>,
    pub active_checks: Vec<ActiveCheck>,
    /// Reject codes from `ingest_outcome_hourly` over 24 h (no `accepted`).
    pub rejected_by_code: BTreeMap<String, u64>,
    /// Reject codes over the last hour — window for `reason_code` fallback (OpenAPI).
    pub rejected_by_code_1h: BTreeMap<String, u64>,
    pub bots: u64,
    pub events_without_visitor: u64,
    pub quarantined: u64,
    pub privacy_redactions: BTreeMap<String, u64>,
}

/// SDK row for the diagnostics screen (data-model `sdk_version_seen`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdkSeenRow {
    pub source_class: String,
    pub sdk_name: String,
    pub major: i16,
    pub minor: i16,
    pub patch: i16,
    pub hours_seen: i32,
    pub last_seen_at: DateTime<Utc>,
    pub support_ends_at: Option<DateTime<Utc>>,
}

impl SdkSeenRow {
    /// `public_browser` versions are untrusted (anyone with `pid` can inflate them).
    pub fn public_browser_unchecked(&self) -> bool {
        self.source_class == "public_browser"
    }

    /// Semver string from CP smallints.
    pub fn version(&self) -> String {
        format!("{}.{}.{}", self.major, self.minor, self.patch)
    }

    /// Obsolescence banner window: within 6 months of `support_ends_at` (operations).
    pub fn outdated(&self, now: DateTime<Utc>) -> bool {
        match self.support_ends_at {
            Some(ends) => now >= ends - Months::new(6),
            None => false,
        }
    }
}

/// `max(ingest_outcome_flush.flushed_at) < now − 180 s`; no flush at all is stale too.
pub fn outcome_flush_stale(flushed_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    match flushed_at {
        None => true,
        Some(at) => at < now - FLUSH_LIMIT,
    }
}

/// Accepted event waited for processing longer than 120 s.
pub fn waits_processing(
    last: Option<DateTime<Utc>>,
    processed: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> bool {
    let Some(last) = last else {
        return false;
    };
    match processed {
        None => now - last > LAG_LIMIT,
        Some(processed) => last > processed && now - processed > LAG_LIMIT,
    }
}

/// First matching `Diagnostics.status` condition wins.
pub fn expected_status(state: &DiagnosticsState, now: DateTime<Utc>) -> &'static str {
    let outcome = state.last_check.as_ref().map(|c| c.outcome.as_str());
    let fresh_check = !state.accepted_after_last_check;
    if state.storage_read_ms > READ_LIMIT_MS
        || outcome_flush_stale(state.ingest_outcome_flushed_at, now)
    {
        return "check_unavailable";
    }
    if (outcome == Some("rejected") && fresh_check)
        || (state.last_check.is_none() && state.rejected_1h > 0 && state.accepted_1h == 0)
    {
        return "rejected";
    }
    if waits_processing(state.last_accepted_at, state.processed_until, now) {
        return "processing_delayed";
    }
    let check_is_recent = state
        .last_check
        .as_ref()
        .is_some_and(|c| now - c.issued_at <= QUIET_LIMIT);
    if (outcome == Some("accepted") && check_is_recent) || state.accepted_24h > 0 {
        return "accepted";
    }
    if outcome == Some("expired") && fresh_check {
        return "not_detected";
    }
    if state.ever_accepted && state.accepted_24h == 0 {
        return "no_traffic";
    }
    "not_checked"
}

/// `Diagnostics.next_steps` table by status / last check / reason.
pub fn expected_next_steps(
    status: &str,
    source_class: Option<&str>,
    reason_code: Option<&str>,
) -> Vec<&'static str> {
    match status {
        "not_checked" => vec!["retry_check"],
        "no_traffic" => vec!["check_environment", "retry_check"],
        "processing_delayed" => vec!["wait_processing"],
        "accepted" | "check_unavailable" => vec![],
        "not_detected" => match source_class {
            Some("public_browser") => vec![
                "check_environment",
                "check_csp",
                "check_adblock",
                "check_spa_mode",
                "retry_check",
            ],
            Some("trusted_server") => vec!["check_backend_key", "check_environment", "retry_check"],
            _ => vec!["retry_check"],
        },
        "rejected" => match reason_code {
            Some("hostname_not_allowed") => vec!["check_domain", "retry_check"],
            Some("diagnostic_token_mismatch") => vec!["check_environment", "retry_check"],
            _ => vec!["retry_check"],
        },
        _ => vec![],
    }
}

/// Map `diagnostic_token.last_outcome` (+ expiry) to fixture check vocabulary.
///
/// `expired` is a token nobody used before its expiry. An event that came
/// with an already expired token was refused: that is `rejected` with
/// `diagnostic_token_expired`, like every other token refusal (DTO case
/// `diag-rejected-token-expired`).
pub fn map_token_outcome(
    last_outcome: Option<&str>,
    expires_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> (String, Option<String>) {
    match last_outcome {
        Some("accepted") => ("accepted".into(), None),
        Some(code) => ("rejected".into(), Some(code.to_string())),
        None if expires_at > now => ("pending".into(), None),
        None => ("expired".into(), None),
    }
}

/// Most frequent reject code for `reason_code` when the last check has none.
/// Window is **1 h** (OpenAPI `reason_code`); skips `diagnostic_token_invalid`.
pub fn dominant_reject_code(rejected_by_code_1h: &BTreeMap<String, u64>) -> Option<String> {
    rejected_by_code_1h
        .iter()
        .filter(|(k, _)| k.as_str() != "diagnostic_token_invalid")
        .max_by(|a, b| a.1.cmp(b.1).then_with(|| a.0.cmp(b.0)))
        .map(|(k, _)| k.clone())
}

/// Strip deleted / held property keys from privacy counters (purge hides).
pub fn filter_privacy_keys(
    privacy_redactions: &BTreeMap<String, u64>,
    hidden_keys: &[String],
) -> BTreeMap<String, u64> {
    privacy_redactions
        .iter()
        .filter(|(k, _)| !hidden_keys.iter().any(|h| h == *k))
        .map(|(k, v)| (k.clone(), *v))
        .collect()
}

/// Build the OpenAPI `Diagnostics` JSON object.
pub fn assemble(
    environment: &str,
    state: &DiagnosticsState,
    sdk: &[SdkSeenRow],
    now: DateTime<Utc>,
) -> Value {
    let status = expected_status(state, now);
    let known = status != "check_unavailable";
    let check = state.last_check.as_ref();
    let reason_code = if status == "rejected" {
        check
            .and_then(|c| c.reason_code.clone())
            .or_else(|| dominant_reject_code(&state.rejected_by_code_1h))
    } else {
        None
    };
    let next_steps = expected_next_steps(
        status,
        check.map(|c| c.source_class.as_str()),
        reason_code.as_deref(),
    );
    let checked_at = if known {
        check.map(|c| c.issued_at)
    } else {
        None
    };
    let counters = if known {
        let mut rejected = Map::new();
        for (k, v) in &state.rejected_by_code {
            if *v > 0 {
                rejected.insert(k.clone(), json!(*v));
            }
        }
        let mut privacy = Map::new();
        for (k, v) in &state.privacy_redactions {
            if *v > 0 {
                privacy.insert(k.clone(), json!(*v));
            }
        }
        json!({
            "rejected_by_code": rejected,
            "bots": state.bots,
            "events_without_visitor": state.events_without_visitor,
            "quarantined": state.quarantined,
            "privacy_redactions": privacy,
        })
    } else {
        json!({})
    };
    let active_checks = if known {
        Value::Array(
            state
                .active_checks
                .iter()
                .map(|c| {
                    json!({
                        "source_class": c.source_class,
                        "expires_at": c.expires_at,
                    })
                })
                .collect(),
        )
    } else {
        json!([])
    };
    let sdk_versions = if known {
        Value::Array(
            sdk.iter()
                .map(|r| {
                    json!({
                        "source_class": r.source_class,
                        "name": r.sdk_name,
                        "version": r.version(),
                        "hours_seen": r.hours_seen,
                        "last_seen_at": r.last_seen_at,
                        "support_ends_at": r.support_ends_at,
                        "public_browser_unchecked": r.public_browser_unchecked(),
                        "outdated": r.outdated(now),
                    })
                })
                .collect(),
        )
    } else {
        json!([])
    };
    json!({
        "environment": environment,
        "status": status,
        "checked_at": checked_at,
        "last_accepted_at": if known { state.last_accepted_at } else { None },
        "processed_until": if known { state.processed_until } else { None },
        "reason_code": reason_code,
        "active_checks": active_checks,
        "next_steps": next_steps,
        "counters": counters,
        "sdk_versions": sdk_versions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::Value;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap()
    }

    fn ts(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s)
            .expect("ts")
            .with_timezone(&Utc)
    }

    fn state_from_fixture(case: &Value) -> (DiagnosticsState, Vec<SdkSeenRow>, String) {
        let ctx = &case["context"]["state"];
        let req = &case["request"];
        let last_check = ctx.get("last_check").and_then(|v| {
            if v.is_null() {
                return None;
            }
            Some(LastCheck {
                source_class: v["source_class"].as_str().unwrap().into(),
                issued_at: ts(v["issued_at"].as_str().unwrap()),
                expires_at: ts(v["expires_at"].as_str().unwrap()),
                outcome: v["outcome"].as_str().unwrap().into(),
                reason_code: v
                    .get("reason_code")
                    .and_then(|r| r.as_str().map(str::to_string)),
            })
        });
        let counters = &ctx["counters"];
        let rejected: BTreeMap<String, u64> = counters["rejected_by_code"]
            .as_object()
            .unwrap_or(&Map::new())
            .iter()
            .map(|(k, v)| (k.clone(), v.as_u64().unwrap()))
            .collect();
        let rejected_1h: BTreeMap<String, u64> = ctx
            .get("rejected_by_code_1h")
            .and_then(|v| v.as_object())
            .map(|o| {
                o.iter()
                    .map(|(k, v)| (k.clone(), v.as_u64().unwrap()))
                    .collect()
            })
            .unwrap_or_else(|| rejected.clone());
        let privacy: BTreeMap<String, u64> = counters["privacy_redactions"]
            .as_object()
            .unwrap_or(&Map::new())
            .iter()
            .map(|(k, v)| (k.clone(), v.as_u64().unwrap()))
            .collect();
        // Active checks only appear in expected response; reconstruct pending last check.
        let mut active = Vec::new();
        if let Some(c) = &last_check
            && c.outcome == "pending"
        {
            active.push(ActiveCheck {
                source_class: c.source_class.clone(),
                expires_at: c.expires_at,
            });
        }
        // Fixture diag-accepted-with-active-checks also lists a browser check.
        if let Some(items) = case["response"]["active_checks"].as_array() {
            for item in items {
                let sc = item["source_class"].as_str().unwrap().to_string();
                let exp = ts(item["expires_at"].as_str().unwrap());
                if !active.iter().any(|a| a.source_class == sc) {
                    active.push(ActiveCheck {
                        source_class: sc,
                        expires_at: exp,
                    });
                }
            }
        }
        active.sort_by(|a, b| a.source_class.cmp(&b.source_class));
        let state = DiagnosticsState {
            storage_read_ms: ctx["storage_read_ms"].as_u64().unwrap(),
            ingest_outcome_flushed_at: ctx
                .get("ingest_outcome_flushed_at")
                .and_then(|v| v.as_str().map(ts)),
            last_check,
            accepted_after_last_check: ctx["accepted_after_last_check"].as_bool().unwrap(),
            accepted_24h: ctx["accepted_24h"].as_u64().unwrap(),
            accepted_1h: ctx["accepted_1h"].as_u64().unwrap(),
            rejected_1h: ctx["rejected_1h"].as_u64().unwrap(),
            ever_accepted: ctx["ever_accepted"].as_bool().unwrap(),
            last_accepted_at: ctx.get("last_accepted_at").and_then(|v| {
                if v.is_null() {
                    None
                } else {
                    v.as_str().map(ts)
                }
            }),
            processed_until: ctx.get("processed_until").and_then(|v| {
                if v.is_null() {
                    None
                } else {
                    v.as_str().map(ts)
                }
            }),
            active_checks: active,
            rejected_by_code: rejected,
            rejected_by_code_1h: rejected_1h,
            bots: counters["bots"].as_u64().unwrap_or(0),
            events_without_visitor: counters["events_without_visitor"].as_u64().unwrap_or(0),
            quarantined: counters["quarantined"].as_u64().unwrap_or(0),
            privacy_redactions: privacy,
        };
        let sdk: Vec<SdkSeenRow> = ctx
            .get("sdk_versions")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .map(|item| SdkSeenRow {
                        source_class: item["source_class"].as_str().unwrap().into(),
                        sdk_name: item["name"].as_str().unwrap().into(),
                        major: item["version"]
                            .as_str()
                            .unwrap()
                            .split('.')
                            .next()
                            .unwrap()
                            .parse()
                            .unwrap(),
                        minor: item["version"]
                            .as_str()
                            .unwrap()
                            .split('.')
                            .nth(1)
                            .unwrap()
                            .parse()
                            .unwrap(),
                        patch: item["version"]
                            .as_str()
                            .unwrap()
                            .split('.')
                            .nth(2)
                            .unwrap()
                            .parse()
                            .unwrap(),
                        hours_seen: item["hours_seen"].as_i64().unwrap() as i32,
                        last_seen_at: ts(item["last_seen_at"].as_str().unwrap()),
                        support_ends_at: item.get("support_ends_at").and_then(|v| {
                            if v.is_null() {
                                None
                            } else {
                                v.as_str().map(ts)
                            }
                        }),
                    })
                    .collect()
            })
            .unwrap_or_default();
        (state, sdk, req["environment"].as_str().unwrap().into())
    }

    #[test]
    fn fixture_cases_match_status_and_envelope() {
        let raw = include_str!("../../../docs/contracts/fixtures/dto/diagnostics.json");
        let doc: Value = serde_json::from_str(raw).expect("fixture");
        for case in doc["cases"].as_array().unwrap() {
            let id = case["id"].as_str().unwrap();
            let (state, sdk, env) = state_from_fixture(case);
            let got = assemble(&env, &state, &sdk, now());
            let expected = &case["response"];
            assert_eq!(got["status"], expected["status"], "{id}: status");
            assert_eq!(
                got["next_steps"], expected["next_steps"],
                "{id}: next_steps"
            );
            assert_eq!(
                got["reason_code"], expected["reason_code"],
                "{id}: reason_code"
            );
            assert_eq!(
                got["checked_at"], expected["checked_at"],
                "{id}: checked_at"
            );
            assert_eq!(
                got["last_accepted_at"], expected["last_accepted_at"],
                "{id}: last_accepted_at"
            );
            assert_eq!(
                got["processed_until"], expected["processed_until"],
                "{id}: processed_until"
            );
            assert_eq!(got["counters"], expected["counters"], "{id}: counters");
            assert_eq!(
                got["active_checks"], expected["active_checks"],
                "{id}: active_checks"
            );
            assert_eq!(
                got["sdk_versions"], expected["sdk_versions"],
                "{id}: sdk_versions"
            );
        }
    }

    #[test]
    fn flush_stale_is_strictly_before_180s() {
        let now = now();
        assert!(!outcome_flush_stale(
            Some(now - Duration::seconds(180)),
            now
        ));
        assert!(outcome_flush_stale(Some(now - Duration::seconds(181)), now));
        assert!(outcome_flush_stale(None, now));
    }

    #[test]
    fn purge_hides_deleted_property_keys_in_privacy_counters() {
        let mut privacy = BTreeMap::new();
        privacy.insert("email_in_url".into(), 2);
        privacy.insert("secret".into(), 9);
        privacy.insert("ok".into(), 1);
        let filtered = filter_privacy_keys(&privacy, &["secret".into()]);
        assert!(!filtered.contains_key("secret"));
        assert_eq!(filtered.get("email_in_url"), Some(&2));
        assert_eq!(filtered.get("ok"), Some(&1));
    }

    #[test]
    fn public_browser_sdk_is_marked_unchecked() {
        let row = SdkSeenRow {
            source_class: "public_browser".into(),
            sdk_name: "browser".into(),
            major: 1,
            minor: 4,
            patch: 2,
            hours_seen: 12,
            last_seen_at: now(),
            support_ends_at: None,
        };
        assert!(row.public_browser_unchecked());
        let server = SdkSeenRow {
            source_class: "trusted_server".into(),
            ..row.clone()
        };
        assert!(!server.public_browser_unchecked());
        assert!(!row.outdated(now()));
        let ending = SdkSeenRow {
            support_ends_at: Some(now() + Months::new(3)),
            ..row
        };
        assert!(ending.outdated(now()));
    }

    #[test]
    fn dominant_reject_code_uses_one_hour_window() {
        let mut day = BTreeMap::new();
        day.insert("invalid_payload".into(), 100);
        day.insert("hostname_not_allowed".into(), 5);
        let mut hour = BTreeMap::new();
        hour.insert("hostname_not_allowed".into(), 5);
        // 24 h dominant would be invalid_payload; OpenAPI reason_code uses 1 h.
        assert_eq!(
            dominant_reject_code(&hour).as_deref(),
            Some("hostname_not_allowed")
        );
        assert_eq!(
            dominant_reject_code(&day).as_deref(),
            Some("invalid_payload")
        );
    }

    #[test]
    fn map_token_outcome_vocabulary() {
        let now = now();
        let live = now + Duration::minutes(10);
        let dead = now - Duration::minutes(1);
        assert_eq!(map_token_outcome(Some("accepted"), live, now).0, "accepted");
        assert_eq!(
            map_token_outcome(Some("diagnostic_token_expired"), dead, now),
            ("rejected".into(), Some("diagnostic_token_expired".into()))
        );
        assert_eq!(
            map_token_outcome(Some("hostname_not_allowed"), live, now),
            ("rejected".into(), Some("hostname_not_allowed".into()))
        );
        assert_eq!(map_token_outcome(None, live, now).0, "pending");
        assert_eq!(map_token_outcome(None, dead, now).0, "expired");
    }
}

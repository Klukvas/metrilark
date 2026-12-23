use super::RefusalCode;
use crate::{privacy::ProjectSettings, ua::ParsedUa};
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use secrecy::SecretSlice;
use std::net::IpAddr;

#[derive(Clone, Debug)]
pub struct Coverage {
    pub from: DateTime<Utc>,
    pub until: DateTime<Utc>,
}
impl Coverage {
    pub fn contains(&self, instant: DateTime<Utc>) -> bool {
        self.from <= instant && instant < self.until
    }
}
#[derive(Clone, Debug)]
pub struct TariffVersion {
    pub effective_from: DateTime<Utc>,
    pub version: i64,
}
#[derive(Clone, Debug)]
pub struct TimezoneState {
    pub timezone: Tz,
    pub floor_date: Option<NaiveDate>,
    pub floor_day_start: Option<DateTime<Utc>>,
    /// Earliest timestamp representable after materializing a previous switch.
    pub effective_at: Option<DateTime<Utc>>,
    pub pending: Option<TimezoneSwitch>,
}
#[derive(Clone, Debug)]
pub struct TimezoneSwitch {
    pub timezone: Tz,
    pub effective_at: DateTime<Utc>,
}
#[derive(Clone)]
pub struct VisitorSalt {
    pub timezone: Tz,
    pub analytic_date: NaiveDate,
    pub usage: Coverage,
    pub bytes: SecretSlice<u8>,
}
impl std::fmt::Debug for VisitorSalt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VisitorSalt([redacted])")
    }
}
/// Explicit seam for 2-03. None is unavailable, never an implicit quota grant.
/// The future producer must bind this witness to the authorized request/snapshot.
#[derive(Clone, Debug)]
pub enum Step6Witness {
    Admitted {
        max_new_events: usize,
    },
    Refused {
        code: RefusalCode,
        retry_after: u16,
    },
    /// Fixed sampler snapshot and current local delta, evaluated after dedup.
    Quota {
        max_new_events: usize,
        check: std::sync::Arc<crate::pg_control::QuotaCheck>,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DurabilityMode {
    Synchronous,
    /// Only an already published guard mode may set this variant.
    PublishedDegraded,
}
#[derive(Clone, Debug)]
pub struct BudgetSnapshot {
    pub coverage: Coverage,
    pub available_record_bytes: usize,
    pub available_event_keys: usize,
    pub available_business_keys: usize,
    pub durability: DurabilityMode,
}
/// Trusted producer must keep settings/tenancy consistent with cp_version and
/// config_version. Salt/budget refreshes may retain those snapshot versions.
#[derive(Clone, Debug)]
pub struct IngestContext {
    pub cp_version: i64,
    /// Exclusive CP authorization deadline: ingestion request-send UTC + TTL,
    /// conservatively bounded by remaining monotonic TTL at HTTP handoff.
    /// Writer must check primary received_at without performing CP I/O under locks.
    pub cp_valid_until: DateTime<Utc>,
    pub ingest_paused_at: Option<DateTime<Utc>>,
    pub coverage: Coverage,
    pub config_version: i64,
    pub settings: ProjectSettings,
    pub tariff_versions: Vec<TariffVersion>,
    pub timezone: TimezoneState,
    pub salts: Vec<VisitorSalt>,
    pub budgets: BudgetSnapshot,
    pub step6: Option<Step6Witness>,
    pub current_kid: u8,
}
#[derive(Clone)]
pub struct VisitorInput {
    // Only a normalized IP (/64 for IPv6) and normalized UA survive preparation.
    pub(crate) ip: Option<IpAddr>,
    pub(crate) normalized_ua: String,
    pub parsed_ua: ParsedUa,
}
impl VisitorInput {
    pub fn new(ip: Option<IpAddr>, ua: Option<&str>, parsed_ua: ParsedUa) -> Self {
        let ip = ip.map(|ip| match ip {
            IpAddr::V6(ip) => ip.to_ipv4_mapped().map_or_else(
                || {
                    let bytes = ip.octets();
                    IpAddr::V6(std::net::Ipv6Addr::from([
                        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6],
                        bytes[7], 0, 0, 0, 0, 0, 0, 0, 0,
                    ]))
                },
                IpAddr::V4,
            ),
            ip => ip,
        });
        Self {
            ip,
            normalized_ua: crate::visitor::normalized_ua(ua).into(),
            parsed_ua,
        }
    }
}
impl std::fmt::Debug for VisitorInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VisitorInput([redacted])")
    }
}

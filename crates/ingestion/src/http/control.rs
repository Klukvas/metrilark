//! Trusted control-plane seam. Adapters own key hashes and bounded caches.
use crate::{
    SourceClass,
    journal::{AuthorizedTenant, EnvKind, IngestContext, RefusalCode},
};
use chrono::{DateTime, Utc};
use secrecy::{ExposeSecret, SecretString};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

pub const CACHE_TTL: Duration = Duration::from_secs(60);
/// A public identifier and its plan may be served after a failed read for five
/// minutes past [`CACHE_TTL`]: 360 s from the send of the read that produced it.
pub const STALE_IF_ERROR_TTL: Duration = Duration::from_secs(360);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyChannel {
    Public,
    Backend,
}

/// Validated, normalized credentials. Debug never reveals their contents.
pub struct Credential {
    pub channel: KeyChannel,
    pub environment: EnvKind,
    value: SecretString,
}
impl Credential {
    pub(crate) fn new(channel: KeyChannel, environment: EnvKind, value: SecretString) -> Self {
        Self {
            channel,
            environment,
            value,
        }
    }
    /// An owned copy for a detached refresh task, which outlives the request.
    pub(crate) fn duplicate(&self) -> Self {
        Self::new(
            self.channel,
            self.environment,
            SecretString::from(self.value.expose_secret().to_owned()),
        )
    }
}
impl ExposeSecret<str> for Credential {
    /// Only a trusted adapter should expose this to hash/lookup the credential.
    fn expose_secret(&self) -> &str {
        self.value.expose_secret()
    }
}
impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credential([redacted])")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectState {
    Active,
    Suspended,
    Deleted,
    Hold,
}

/// Provenance of SQL-derived bounds, retained for explicit test scenarios.
/// Never log a tenant's subscription state or expose it in responses.
#[derive(Clone, Copy, Debug)]
pub enum EntitlementState {
    Paid,
    Internal,
    Trial {
        trial_eligible: bool,
    },
    PastDue,
    Inactive,
    Hold,
    /// Ingestion is allowed by the organization (a trial started) but no plan
    /// version stands behind it: while that window is open a consistency error
    /// (503), never a fallback tariff (2-02, M-2); once it closed, a quota stop.
    VersionMissing,
}

/// SQL-derived entitlement interval; no subscription policy is duplicated here.
/// Trial eligibility, trial expiry, past_due grace and cancellation are folded
/// into these bounds by organization_plan_view (ADR-0004 §2a).
#[derive(Clone, Debug)]
pub struct WindowQuota {
    pub limits: metrilark_metering::QuotaLimits,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

#[derive(Clone, Debug)]
pub struct PlanEntitlements {
    pub state: EntitlementState,
    pub quota: Option<Arc<WindowQuota>>,
    pub ingest_allowed_from: Option<DateTime<Utc>>,
    pub ingest_stops_at: Option<DateTime<Utc>>,
}
impl PlanEntitlements {
    /// A snapshot that contradicts itself at `now` (503, not a quota stop).
    /// A missing plan version matters only while the window is open: an
    /// expired trial without its version stays the quota stop (429) it was.
    pub(crate) fn valid(&self, now: DateTime<Utc>) -> bool {
        let bounded = !matches!(
            self.state,
            EntitlementState::Trial {
                trial_eligible: true
            } | EntitlementState::PastDue
        ) || self.ingest_stops_at.is_some();
        let unbacked = matches!(self.state, EntitlementState::VersionMissing) && self.open(now);
        bounded && !unbacked
    }
    /// `ingest_allowed_from <= now < ingest_stops_at`, whatever the state.
    fn open(&self, now: DateTime<Utc>) -> bool {
        self.ingest_allowed_from.is_some_and(|from| now >= from)
            && self.ingest_stops_at.is_none_or(|until| now < until)
    }
    pub(crate) fn allows(&self, now: DateTime<Utc>) -> bool {
        !matches!(
            self.state,
            EntitlementState::Inactive
                | EntitlementState::Hold
                | EntitlementState::VersionMissing
                | EntitlementState::Trial {
                    trial_eligible: false
                }
        ) && self.open(now)
    }
}

/// Explicit 2-03 seam: counts all submitted events, including rejected/duplicates.
/// A CP adapter must never manufacture Admitted when admission is unavailable.
#[derive(Clone, Copy, Debug)]
pub enum RequestAdmission {
    Admitted { max_events: usize },
    Refused { code: RefusalCode, retry_after: u16 },
    Unavailable,
}

#[derive(Clone, Debug)]
pub struct Resolved {
    pub tenant: AuthorizedTenant,
    pub key_channel: KeyChannel,
    pub project_state: ProjectState,
    pub organization_hold: bool,
    /// Environment-wide operator pause, shared by every public ID and backend key.
    /// Adapters must refresh this with the environment snapshot; never use suspended_at.
    pub ingest_paused_at: Option<DateTime<Utc>>,
    /// Time when the CP lookup was SENT, not when its response arrived.
    pub fetched_at: Instant,
    /// Ingestion UTC sampled at the same request-send point as fetched_at.
    /// Kept explicitly: a monotonic Instant cannot be compared to primary UTC.
    pub fetched_at_utc: DateTime<Utc>,
    pub plan: PlanEntitlements,
    /// Includes allowed_hostnames, name filters, salts and tariff history.
    pub context: Arc<IngestContext>,
    /// Journal budget the sampler already refused. HTTP answers with this
    /// reason before the writer; it is not collapsed into a stale snapshot.
    pub budget_refusal: Option<crate::journal::UnavailableReason>,
    pub admission: Option<RequestAdmission>,
    /// Row id of the `public_identifier` or `backend_key` behind the credential.
    pub key_id: Uuid,
    /// Set only by an adapter serving a public record after a failed primary
    /// read. A backend record carrying it is never valid.
    pub stale_until: Option<DateTime<Utc>>,
    /// Hard bound known to the record itself (next plan version, rotated
    /// identifier `valid_until`, backend key `expires_at`): nothing extends it.
    pub not_after: Option<DateTime<Utc>>,
}
impl Resolved {
    pub(super) fn matches(&self, credential: &Credential) -> bool {
        let source = match credential.channel {
            KeyChannel::Public => SourceClass::PublicBrowser,
            KeyChannel::Backend => SourceClass::TrustedServer,
        };
        self.key_channel == credential.channel
            && self.tenant.env_kind == credential.environment
            && self.tenant.source_class == source
    }
    /// Fresh: 60 s from the send. Stale (public only): up to `stale_until`, at
    /// most 360 s from the send. Never past `not_after`.
    pub(super) fn valid_until(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let (ttl, utc_deadline) = match (self.stale_until, self.key_channel) {
            (None, _) => (CACHE_TTL, self.utc_deadline(CACHE_TTL)?),
            (Some(until), KeyChannel::Public) => (
                STALE_IF_ERROR_TTL,
                until.min(self.utc_deadline(STALE_IF_ERROR_TTL)?),
            ),
            (Some(_), KeyChannel::Backend) => return None,
        };
        let utc_deadline = self
            .not_after
            .map_or(utc_deadline, |bound| utc_deadline.min(bound));
        let age = Instant::now().checked_duration_since(self.fetched_at)?;
        let remaining = ttl.checked_sub(age)?;
        // Either clock can expire a snapshot; neither can extend the other.
        let monotonic_deadline =
            now.checked_add_signed(chrono::Duration::from_std(remaining).ok()?)?;
        (now >= self.fetched_at_utc && now < utc_deadline && !remaining.is_zero())
            .then_some(utc_deadline.min(monotonic_deadline))
    }
    fn utc_deadline(&self, ttl: Duration) -> Option<DateTime<Utc>> {
        self.fetched_at_utc
            .checked_add_signed(chrono::Duration::from_std(ttl).ok()?)
    }
    pub(crate) fn fresh(&self, now: DateTime<Utc>) -> bool {
        self.valid_until(now).is_some()
    }
}

// Keep the overwhelmingly common resolved answer inline on every cache hit.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum Lookup {
    Resolved(Resolved),
    Unknown,
    /// The adapter knew this key lately, its record has run out and could not
    /// be read again: the HTTP layer answers with the expiry cause of the
    /// channel. Never a record: nothing expired leaves the adapter.
    Expired,
    /// A cold miss whose load failed: nothing could be read about the key
    /// inside the deadline, and nothing says its record ran out.
    Unavailable,
    /// Authenticated scope, but its plan could not be read or served.
    PlanUnavailable {
        stale: bool,
    },
    /// A public identifier no cache answered, refused by the failed-search
    /// gate before its primary search was sent (ADR-0004 п. 5).
    Limited(crate::admission::FailedLookupRefusal),
}

/// Only primary-backed token search results may classify an attempt as a
/// failure. 3-06 supplies records/reservation; until then the default stub does
/// not pretend that every syntactically valid token is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticLookup {
    NotImplemented,
    Unknown,
    /// The primary returns an ID only for the authorized project, even when
    /// its token is no longer usable or its environment/source binding differs.
    Found {
        token_id: Uuid,
        status: DiagnosticTokenStatus,
    },
    Unavailable,
}

/// The lookup status is advisory; 3-06 must reserve the returned ID atomically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticTokenStatus {
    Ok,
    Expired,
    Replaced,
    Exhausted,
    BindingMismatch(DiagnosticBindingMismatch),
}

/// Authoritative answer of `diagnostic_token_reserve` before the journal write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticReserve {
    Ok,
    Unknown,
    Expired,
    Replaced,
    Exhausted,
    BindingMismatch,
    Unavailable,
}

/// Closed `diagnostic_token_outcome` codes written after the response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticOutcome {
    Accepted,
    Expired,
    Exhausted,
    Replaced,
    Mismatch,
    InvalidPayload,
    PayloadTooLarge,
    InvalidOccurredAt,
    EventTooOld,
    HostnameNotAllowed,
    EventNameBlocked,
    QuotaExceeded,
    RateLimited,
    TemporarilyUnavailable,
}
impl DiagnosticOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Expired => "diagnostic_token_expired",
            Self::Exhausted => "diagnostic_token_exhausted",
            Self::Replaced => "diagnostic_token_replaced",
            Self::Mismatch => "diagnostic_token_mismatch",
            Self::InvalidPayload => "invalid_payload",
            Self::PayloadTooLarge => "payload_too_large",
            Self::InvalidOccurredAt => "invalid_occurred_at",
            Self::EventTooOld => "event_too_old",
            Self::HostnameNotAllowed => "hostname_not_allowed",
            Self::EventNameBlocked => "event_name_blocked",
            Self::QuotaExceeded => "quota_exceeded",
            Self::RateLimited => "rate_limited",
            Self::TemporarilyUnavailable => "temporarily_unavailable",
        }
    }
}

/// The adapter classifies the binding in the same primary lookup. Every
/// mismatch, source class alone included, charges the failure budget
/// (data-model `diagnostic_token`, gate N-01, m3-16).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticBindingMismatch {
    /// Also used when both the environment and source class differ.
    Environment,
    /// The environment matches; only the source class differs.
    SourceClass,
}

/// No raw credential may appear in errors/logs/metric labels or negative caches.
/// Real adapters must use primary CP, hash-only bounded caches and ≤500ms reads.
/// Stale-if-error for public IDs and background refresh belong to the adapter,
/// which marks a stale record with [`Resolved::stale_until`].
pub trait ControlPlane: Send + Sync {
    /// Re-evaluate the current sampler cut after a body read, without CP I/O.
    fn recheck_admission(&self, resolved: Resolved) -> (Resolved, crate::admission::Snapshot) {
        (resolved, self.admission_snapshot())
    }

    /// Local publication notifications; adapters must never call back into CP
    /// while a rate-limit mutex is held. Weak ownership follows the router.
    fn attach_rate_limits(&self, _rates: std::sync::Weak<crate::admission::RateLimits>) {}

    /// Current sampler cut; never cached with the 60-second CP record.
    fn admission_snapshot(&self) -> crate::admission::Snapshot {
        Ok(None)
    }

    /// Hash of the normalized token and its authorized binding; no raw token.
    /// Unknown may be cached only within that binding; mismatch never is.
    fn diagnostic_token_lookup(
        &self,
        _digest: [u8; 32],
        _tenant: &AuthorizedTenant,
    ) -> impl Future<Output = DiagnosticLookup> + Send {
        async { DiagnosticLookup::NotImplemented }
    }

    /// Atomic tag reservation before the journal transaction (limit 10).
    fn diagnostic_token_reserve(
        &self,
        _token_id: Uuid,
        _tenant: &AuthorizedTenant,
        _event_tag: [u8; 8],
    ) -> impl Future<Output = DiagnosticReserve> + Send {
        async { DiagnosticReserve::Unavailable }
    }

    /// Best-effort `last_outcome` after the response is decided; never on ACK.
    fn diagnostic_token_outcome(
        &self,
        _token_id: Uuid,
        _project_id: Uuid,
        _outcome: DiagnosticOutcome,
    ) {
    }

    fn lookup(&self, credential: &Credential) -> impl Future<Output = Lookup> + Send;
    /// A public identifier lookup under the failed-search gate (ADR-0004
    /// п. 5, 2-37). An adapter with caches overrides this: it reserves right
    /// before a primary search no cache answered, never on a hit (positive or
    /// negative), and spends the permit only when the search reached the
    /// control plane and found nothing. This default has no caches to
    /// consult, so every lookup counts as a primary search: fail closed.
    fn lookup_gated(
        &self,
        credential: &Credential,
        gate: &crate::admission::PublicIdGate,
    ) -> impl Future<Output = Lookup> + Send {
        async move {
            let mut permit = match gate.reserve() {
                Ok(permit) => permit,
                Err(refusal) => return Lookup::Limited(refusal),
            };
            permit.arm();
            let lookup = self.lookup(credential).await;
            if matches!(lookup, Lookup::Unknown) {
                permit.failed();
            } else {
                permit.released();
            }
            lookup
        }
    }
    /// Required refresh reads primary CP, bypassing positive/negative caches and
    /// stale-if-error. Timestamp the request SEND, including its network latency.
    /// An adapter without this capability must fail closed, never call lookup.
    fn refresh(&self, _credential: &Credential) -> impl Future<Output = Lookup> + Send {
        async { Lookup::Unavailable }
    }
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
    /// A backend key passed the whole authorization of a request, the recheck
    /// after its body included. `from_browser`: the request carried `Origin`
    /// or `Sec-Fetch-Site` (ADR-0010 п. 2). Diagnostics only: it must neither
    /// wait nor fail, so an adapter without it loses nothing but the stamp.
    fn key_used(&self, _resolved: &Resolved, _from_browser: bool) {}
}

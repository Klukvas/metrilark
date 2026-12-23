//! `ingest_cp_lookup_total{channel, result}` and
//! `ingest_cp_read_failures_total{source}`: closed label values only, never
//! an identifier, a hash or an organization.
use crate::http::KeyChannel;

pub(crate) const LOOKUP_TOTAL: &str = "ingest_cp_lookup_total";

/// How a lookup or refresh was answered; background refreshes are not counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Fresh positive cache entry.
    Hit,
    /// Public record served after a failed load or inside the key's pause.
    Stale,
    /// Read from primary (synchronous load or refresh).
    Loaded,
    /// Primary answered with a definite "unknown".
    Unknown,
    /// Negative cache entry.
    NegativeHit,
    /// Known lately, nothing servable now (the HTTP layer names the expiry).
    Expired,
    /// Nothing to serve: a key never loaded whose load failed.
    Unavailable,
    /// A public identifier no cache answered, refused by the failed-search
    /// gate before its read was sent (ADR-0004 п. 5).
    Limited,
}

impl Outcome {
    #[cfg(test)]
    pub(crate) const ALL: [Self; 8] = [
        Self::Hit,
        Self::Stale,
        Self::Loaded,
        Self::Unknown,
        Self::NegativeHit,
        Self::Expired,
        Self::Unavailable,
        Self::Limited,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::Stale => "stale",
            Self::Loaded => "loaded",
            Self::Unknown => "unknown",
            Self::NegativeHit => "negative_hit",
            Self::Expired => "expired",
            Self::Unavailable => "unavailable",
            Self::Limited => "limited",
        }
    }
}

pub(crate) const fn channel_label(channel: KeyChannel) -> &'static str {
    match channel {
        KeyChannel::Public => "public",
        KeyChannel::Backend => "backend",
    }
}

pub(super) fn count(channel: KeyChannel, outcome: Outcome) {
    metrics::counter!(
        LOOKUP_TOTAL,
        "channel" => channel_label(channel),
        "result" => outcome.label()
    )
    .increment(1);
}

/// `ingest_cp_read_failures_total{source}`: every failed read of the control
/// plane, the detached ones included, so a primary failing for 15 s is seen
/// even when every request is answered from a cache. A load that got no
/// slot in time is counted too, apart from the reads.
pub(crate) const READ_FAILURES_TOTAL: &str = "ingest_cp_read_failures_total";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadSource {
    /// A record read on the request path (lookup or refresh).
    Record,
    /// A request load that got no load slot in time: no read was sent.
    RecordQueue,
    /// A detached refresh of a hot record or retry of a paused key.
    RecordBackground,
    /// The journal budget snapshot.
    Budget,
}

impl ReadSource {
    #[cfg(test)]
    pub(crate) const ALL: [Self; 4] = [
        Self::Record,
        Self::RecordQueue,
        Self::RecordBackground,
        Self::Budget,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Record => "record",
            Self::RecordQueue => "record_queue",
            Self::RecordBackground => "record_background",
            Self::Budget => "budget",
        }
    }
}

pub(super) fn count_read_failure(source: ReadSource) {
    metrics::counter!(READ_FAILURES_TOTAL, "source" => source.label()).increment(1);
}

//! Retired-kid cut (ADR-0001 §5 «Retired kid cut», ADR-0002 §6).
//!
//! Before old-kid rows are counted down a confirmed cut is needed: no writer
//! or in-flight request inserts the old kid any more (the in-flight bound is
//! proven on the primary, never from client ACK), and
//! `max_accepted_at + 7d + 93min < rotation_at + 7d + 4h`, i.e.
//! `max_accepted_at < rotation_at + 147min`. Unknown → CLOSED/privacy
//! incident. The destruction threshold «not earlier than 7 days + 4 h after
//! the rotation» is neither computed nor extended here.
//!
//! `rotation_at` and the confirmation that every live writer stopped inserting
//! the old kid come from the keyring owner (2-02); this module only decides.
use super::schedule::healthy_bound_minutes;
use chrono::{DateTime, Duration as Span, Utc};

/// The key destruction threshold of ADR-0002 §6 after the rotation.
pub const DESTRUCTION_MIN: i64 = 7 * 24 * 60 + 4 * 60;
/// Longest key window (business, 7 days) in minutes.
pub const KEY_WINDOW_MIN: i64 = 7 * 24 * 60;

/// Evidence supplied by the keyring owner (2-02).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetiredKidEvidence {
    pub kid: i16,
    pub rotation_at: DateTime<Utc>,
    /// Every live writer confirmed it no longer inserts `kid` from this instant.
    pub writers_confirmed_at: DateTime<Utc>,
}

/// What the lifecycle measured on the primary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Measured {
    /// No key-writer transaction begun before `writers_confirmed_at` lives.
    pub inflight_cut_proven: bool,
    /// Every keytable leaf is a well-formed lifecycle leaf (no foreign leaf).
    pub inventory_complete: bool,
    /// Latest accepted_at of any old-kid row; None: no such row.
    pub max_accepted_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KidCut {
    Proven,
    Unknown(&'static str),
    Violated,
}

/// The cut latest accepted_at: `rotation_at + 7d + 4h - 7d - 93min`.
pub fn latest_allowed(rotation_at: DateTime<Utc>) -> DateTime<Utc> {
    rotation_at + Span::minutes(DESTRUCTION_MIN - KEY_WINDOW_MIN - healthy_bound_minutes())
}

pub fn decide(evidence: &RetiredKidEvidence, measured: &Measured) -> KidCut {
    if evidence.writers_confirmed_at < evidence.rotation_at {
        return KidCut::Unknown("confirmation_before_rotation");
    }
    if !measured.inventory_complete {
        return KidCut::Unknown("inventory");
    }
    if !measured.inflight_cut_proven {
        return KidCut::Unknown("inflight");
    }
    match measured.max_accepted_at {
        None => KidCut::Proven,
        Some(max) if max < latest_allowed(evidence.rotation_at) => KidCut::Proven,
        Some(_) => KidCut::Violated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("time")
            .with_timezone(&Utc)
    }

    #[test]
    fn inequality_is_strict_at_147_minutes() {
        let rotation = at("2026-11-01T00:00:00Z");
        assert_eq!(latest_allowed(rotation) - rotation, Span::minutes(147));
        let evidence = RetiredKidEvidence {
            kid: 1,
            rotation_at: rotation,
            writers_confirmed_at: rotation + Span::minutes(3),
        };
        let measured = |max| Measured {
            inflight_cut_proven: true,
            inventory_complete: true,
            max_accepted_at: Some(max),
        };
        let limit = rotation + Span::minutes(147);
        assert_eq!(
            decide(&evidence, &measured(limit - Span::microseconds(1))),
            KidCut::Proven
        );
        assert_eq!(decide(&evidence, &measured(limit)), KidCut::Violated);
        assert_eq!(
            decide(&evidence, &measured(limit + Span::microseconds(1))),
            KidCut::Violated
        );
        // max + 7d + 93min < rotation + 7d + 4h, written out.
        let max = limit - Span::microseconds(1);
        assert!(
            max + Span::days(7) + Span::minutes(93) < rotation + Span::days(7) + Span::hours(4)
        );
    }

    #[test]
    fn unknown_inputs_never_prove_the_cut() {
        let rotation = at("2026-11-01T00:00:00Z");
        let evidence = RetiredKidEvidence {
            kid: 1,
            rotation_at: rotation,
            writers_confirmed_at: rotation,
        };
        let ok = Measured {
            inflight_cut_proven: true,
            inventory_complete: true,
            max_accepted_at: None,
        };
        assert_eq!(decide(&evidence, &ok), KidCut::Proven);
        assert_eq!(
            decide(
                &evidence,
                &Measured {
                    inflight_cut_proven: false,
                    ..ok
                }
            ),
            KidCut::Unknown("inflight")
        );
        assert_eq!(
            decide(
                &evidence,
                &Measured {
                    inventory_complete: false,
                    ..ok
                }
            ),
            KidCut::Unknown("inventory")
        );
        let early = RetiredKidEvidence {
            writers_confirmed_at: rotation - Span::seconds(1),
            ..evidence
        };
        assert_eq!(
            decide(&early, &ok),
            KidCut::Unknown("confirmation_before_rotation")
        );
    }
}

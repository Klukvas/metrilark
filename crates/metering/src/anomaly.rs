//! Conservative anomaly decisions over genuine closed UTC hours (ADR-0004 §9).

/// Counts from one complete raw journal hour of one production project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnomalyHour {
    pub billable: i64,
    pub accepted: i64,
    pub bot: i64,
    /// False for folded seed rows, partial activation hours or missing evidence.
    pub genuine_hour: bool,
}

impl AnomalyHour {
    fn valid(self) -> bool {
        self.genuine_hour
            && self.billable >= 0
            && self.bot >= 0
            && self.accepted >= self.billable
            && self.accepted >= self.bot
            && i128::from(self.billable) + i128::from(self.bot) == i128::from(self.accepted)
    }

    fn share_exceeds(self, other: Self, factor: u128) -> bool {
        // Valid inputs fit i64; three products fit u128, including factor 3.
        self.bot as u128 * other.accepted.max(1) as u128
            > factor * other.bot as u128 * self.accepted.max(1) as u128
    }
}

/// Preserve integral count evidence before binding PostgreSQL numeric.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AnomalyValue {
    Count(i64),
    Share { bot: i64, accepted: i64 },
}

impl AnomalyValue {
    /// Integer operands bound directly to PostgreSQL's unrestricted numeric.
    pub fn ratio(self) -> (i64, i64) {
        match self {
            Self::Count(value) => (value, 1),
            Self::Share { bot, accepted } => (bot, accepted),
        }
    }
}

/// The installed control-plane report kind and its observed value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QuotaAnomaly {
    pub kind: &'static str,
    pub value: AnomalyValue,
}

/// Detect strict billable and bot-share spikes against seven preceding days.
///
/// The caller supplies exactly the same UTC hour on each of the seven previous
/// days, after grouping production billable and bot cells across source classes.
/// Missing days must not be synthesized as zero. The nearest-rank p95 of seven
/// values is their maximum. Genuine zero-traffic hours have a zero bot share.
/// Folded seed counts are not hourly evidence: the caller marks partial or
/// seeded hours false until the same UTC slot on eight dates has raw evidence.
pub fn quota_anomalies(current: AnomalyHour, history: &[AnomalyHour]) -> Vec<QuotaAnomaly> {
    if history.len() != 7 || !current.valid() || !history.iter().all(|hour| hour.valid()) {
        return Vec::new();
    }
    let billable_p95 = history.iter().map(|hour| hour.billable).max().unwrap_or(0);
    let bot_p95 = history
        .iter()
        .copied()
        .reduce(|maximum, hour| {
            if hour.share_exceeds(maximum, 1) {
                hour
            } else {
                maximum
            }
        })
        .unwrap_or(current);
    let mut anomalies = Vec::with_capacity(2);
    if current.billable > 50_000 && i128::from(current.billable) > 10 * i128::from(billable_p95) {
        anomalies.push(QuotaAnomaly {
            kind: "billable_spike",
            value: AnomalyValue::Count(current.billable),
        });
    }
    if current.share_exceeds(bot_p95, 3) {
        anomalies.push(QuotaAnomaly {
            kind: "bot_share",
            value: AnomalyValue::Share {
                bot: current.bot,
                accepted: current.accepted,
            },
        });
    }
    anomalies
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hour(billable: i64, bot: i64) -> AnomalyHour {
        AnomalyHour {
            billable,
            accepted: billable + bot,
            bot,
            genuine_hour: true,
        }
    }

    #[test]
    fn share_evidence_keeps_exact_three_to_one_and_the_smallest_positive_ratio() {
        let exact = quota_anomalies(
            hour(9_007_199_254_740_993, 27_021_597_764_222_979),
            &[hour(1, 0); 7],
        );
        assert_eq!(
            exact[1].value.ratio(),
            (27_021_597_764_222_979, 36_028_797_018_963_972)
        );
        let tiny = quota_anomalies(hour(i64::MAX - 1, 1), &[hour(1, 0); 7]);
        assert_eq!(tiny.last().unwrap().value.ratio(), (1, i64::MAX));
    }

    #[test]
    fn strict_volume_thresholds_and_seven_point_nearest_rank_p95() {
        for (baseline, current, expected) in [
            (0, 50_000, false),
            (0, 50_001, true),
            (5_001, 50_010, false),
            (5_001, 50_011, true),
            (6_000, 50_001, false),
            (i64::MAX, i64::MAX, false),
        ] {
            let mut history = [hour(0, 0); 7];
            history[3] = hour(baseline, 0);
            let actual = quota_anomalies(hour(current, 0), &history);
            assert_eq!(!actual.is_empty(), expected, "{baseline} -> {current}");
            if expected {
                assert_eq!(actual[0].kind, "billable_spike");
                assert_eq!(actual[0].value, AnomalyValue::Count(current));
            }
        }
    }

    #[test]
    fn reported_billable_evidence_remains_exact_above_f64_integer_precision() {
        let actual = quota_anomalies(hour(9_007_199_254_740_993, 0), &[hour(1, 0); 7]);
        assert_eq!(actual[0].value, AnomalyValue::Count(9_007_199_254_740_993));
        assert_eq!(actual[0].value.ratio(), (9_007_199_254_740_993, 1));
    }

    #[test]
    fn strict_bot_share_threshold_and_zero_baseline() {
        for (baseline, current, expected) in [
            (hour(3, 1), hour(1, 3), false),
            (hour(3, 1), hour(0, 4), true),
            (hour(7, 3), hour(1, 9), false),
            (hour(1, 0), hour(1, 0), false),
            (hour(0, 0), hour(1, 1), true),
            (hour(0, 1), hour(0, 1), false),
            (hour(0, i64::MAX), hour(0, i64::MAX), false),
            (hour(i64::MAX, 0), hour(0, i64::MAX), true),
        ] {
            let actual = quota_anomalies(current, &[baseline; 7]);
            assert_eq!(!actual.is_empty(), expected, "{baseline:?} -> {current:?}");
            if expected {
                assert_eq!(actual[0].kind, "bot_share");
                assert_eq!(
                    actual[0].value,
                    AnomalyValue::Share {
                        bot: current.bot,
                        accepted: current.accepted
                    }
                );
            }
        }
        let mut history = [hour(9, 1); 7];
        history[4] = hour(1, 1);
        assert!(quota_anomalies(hour(1, 9), &history).is_empty());
    }

    #[test]
    fn insufficient_extra_seeded_and_partial_history_are_silent() {
        let baseline = hour(0, 0);
        let current = hour(60_000, 60_000);
        for length in [0, 1, 6, 8] {
            assert!(quota_anomalies(current, &vec![baseline; length]).is_empty());
        }
        for index in 0..7 {
            let mut history = [baseline; 7];
            history[index].genuine_hour = false;
            assert!(quota_anomalies(current, &history).is_empty());
        }
        assert!(
            quota_anomalies(
                AnomalyHour {
                    genuine_hour: false,
                    ..current
                },
                &[baseline; 7]
            )
            .is_empty()
        );
        assert_eq!(quota_anomalies(current, &[baseline; 7]).len(), 2);
    }

    #[test]
    fn signed_seed_and_incoherent_dimensions_are_not_hourly_evidence() {
        for invalid in [
            hour(-1, 0),
            hour(0, -1),
            AnomalyHour {
                accepted: 0,
                ..hour(1, 0)
            },
            AnomalyHour {
                accepted: 3,
                ..hour(1, 1)
            },
        ] {
            assert!(quota_anomalies(invalid, &[hour(0, 0); 7]).is_empty());
            assert!(quota_anomalies(hour(60_000, 1), &[invalid; 7]).is_empty());
        }
    }
}

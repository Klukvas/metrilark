//! Which quota letters a window owes (ADR-0004 п. 11). The source is the
//! admission counter mirrored into the control plane, never the ledger: the
//! signed sum of `prod_billable` and the `stopped` flag of `quota_state`.
//! Staging has no threshold here: its stop is a banner from the flag alone.

/// `quota_notice.threshold` values this module decides. `anomaly` and
/// `upgrade_suggest` belong to other passes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NoticeThreshold {
    Eighty,
    Hundred,
    Stop,
}

impl NoticeThreshold {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Eighty => "80",
            Self::Hundred => "100",
            Self::Stop => "stop",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "80" => Some(Self::Eighty),
            "100" => Some(Self::Hundred),
            "stop" => Some(Self::Stop),
            _ => None,
        }
    }
}

/// The letter a due notice queues. A trial stops at 100 %, so its `100` row
/// carries the stop letter and there is no separate `stop` row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeLetter {
    Reached80,
    Reached100,
    Stopped,
    TrialStopped,
}

/// The current window of one organization as the plan and the mirror see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoticeWindow {
    pub trial: bool,
    pub included_events: i64,
    pub window_credit: i64,
    /// Signed sum of `quota_state_project.prod_billable` of the window.
    pub billable: i128,
    /// `stopped` is in `quota_state.stop_state`: admission refuses production.
    pub stopped: bool,
}

/// A `quota_notice` row already written for this window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SentNotice {
    pub threshold: NoticeThreshold,
    /// Only a paid `stop` row has one: its single repeat is due then.
    pub repeat_after_passed: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DueNotice {
    /// Insert the row and queue the letter once, in one transaction.
    First {
        threshold: NoticeThreshold,
        letter: NoticeLetter,
        /// A paid stop schedules its single repeat 24 h later.
        repeats: bool,
    },
    /// The paid stop repeat: clear `repeat_after` and queue the letter again.
    RepeatStop,
}

/// The paid stop letter is repeated once, this long after the first.
pub const STOP_REPEAT_HOURS: i64 = 24;

/// A share of the included volume plus the window's credits, the way
/// admission places its stop point (credits extend every production point).
pub fn notice_point(included_events: i64, pct: i32, window_credit: i64) -> i128 {
    i128::from(included_events) * i128::from(pct) / 100 + i128::from(window_credit)
}

/// The notices this window owes now, in threshold order. A threshold already
/// in `sent` is never owed again in the window; the stop repeat is owed only
/// while admission still stops the organization.
pub fn due_notices(window: NoticeWindow, sent: &[SentNotice]) -> Vec<DueNotice> {
    let has = |threshold| sent.iter().any(|row| row.threshold == threshold);
    let reached =
        |pct| window.billable >= notice_point(window.included_events, pct, window.window_credit);
    let mut due = Vec::new();
    if reached(80) && !has(NoticeThreshold::Eighty) {
        due.push(DueNotice::First {
            threshold: NoticeThreshold::Eighty,
            letter: NoticeLetter::Reached80,
            repeats: false,
        });
    }
    // A stopped trial is at its 100 % point whatever the mirrored sum shows.
    let hundred = reached(100) || (window.trial && window.stopped);
    if hundred && !has(NoticeThreshold::Hundred) {
        due.push(DueNotice::First {
            threshold: NoticeThreshold::Hundred,
            letter: if window.trial {
                NoticeLetter::TrialStopped
            } else {
                NoticeLetter::Reached100
            },
            repeats: false,
        });
    }
    if window.trial || !window.stopped {
        return due;
    }
    match sent
        .iter()
        .find(|row| row.threshold == NoticeThreshold::Stop)
    {
        None => due.push(DueNotice::First {
            threshold: NoticeThreshold::Stop,
            letter: NoticeLetter::Stopped,
            repeats: true,
        }),
        Some(row) if row.repeat_after_passed == Some(true) => due.push(DueNotice::RepeatStop),
        Some(_) => {}
    }
    due
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paid(billable: i128, stopped: bool) -> NoticeWindow {
        NoticeWindow {
            trial: false,
            included_events: 100_000,
            window_credit: 0,
            billable,
            stopped,
        }
    }

    fn first(due: &[DueNotice]) -> Vec<NoticeThreshold> {
        due.iter()
            .filter_map(|notice| match notice {
                DueNotice::First { threshold, .. } => Some(*threshold),
                DueNotice::RepeatStop => None,
            })
            .collect()
    }

    fn sent(threshold: NoticeThreshold, repeat: Option<bool>) -> SentNotice {
        SentNotice {
            threshold,
            repeat_after_passed: repeat,
        }
    }

    #[test]
    fn paid_points_are_inclusive_and_include_credits() {
        assert!(due_notices(paid(79_999, false), &[]).is_empty());
        assert_eq!(
            first(&due_notices(paid(80_000, false), &[])),
            [NoticeThreshold::Eighty]
        );
        let credited = NoticeWindow {
            window_credit: 5_000,
            ..paid(84_999, false)
        };
        assert!(
            due_notices(credited, &[]).is_empty(),
            "credits move 80 % to 85 000"
        );
        assert_eq!(
            first(&due_notices(paid(100_000, false), &[])),
            [NoticeThreshold::Eighty, NoticeThreshold::Hundred]
        );
    }

    #[test]
    fn negative_signed_sums_owe_nothing() {
        assert!(due_notices(paid(-5, false), &[]).is_empty());
    }

    #[test]
    fn each_threshold_once_per_window() {
        let all = [
            sent(NoticeThreshold::Eighty, None),
            sent(NoticeThreshold::Hundred, None),
            sent(NoticeThreshold::Stop, Some(false)),
        ];
        assert!(due_notices(paid(200_000, true), &all).is_empty());
        assert_eq!(
            first(&due_notices(paid(200_000, true), &all[..1])),
            [NoticeThreshold::Hundred, NoticeThreshold::Stop]
        );
    }

    #[test]
    fn paid_stop_follows_the_admission_flag_and_repeats_once_while_stopped() {
        assert_eq!(
            due_notices(paid(130_000, true), &[])[2],
            DueNotice::First {
                threshold: NoticeThreshold::Stop,
                letter: NoticeLetter::Stopped,
                repeats: true
            }
        );
        assert!(
            !first(&due_notices(paid(130_000, false), &[])).contains(&NoticeThreshold::Stop),
            "no stop letter before admission stops"
        );
        let before = [
            sent(NoticeThreshold::Eighty, None),
            sent(NoticeThreshold::Hundred, None),
        ];
        let waiting = [
            before[0],
            before[1],
            sent(NoticeThreshold::Stop, Some(false)),
        ];
        assert!(due_notices(paid(130_000, true), &waiting).is_empty());
        let passed = [
            before[0],
            before[1],
            sent(NoticeThreshold::Stop, Some(true)),
        ];
        assert_eq!(
            due_notices(paid(130_000, true), &passed),
            [DueNotice::RepeatStop]
        );
        assert!(
            due_notices(paid(130_000, false), &passed).is_empty(),
            "a credit lifted the stop: no repeat"
        );
        let repeated = [before[0], before[1], sent(NoticeThreshold::Stop, None)];
        assert!(
            due_notices(paid(130_000, true), &repeated).is_empty(),
            "one repeat only"
        );
    }

    #[test]
    fn trial_stops_at_one_hundred_with_one_letter_and_no_stop_row() {
        let trial = NoticeWindow {
            trial: true,
            ..paid(100_000, true)
        };
        let due = due_notices(trial, &[]);
        assert_eq!(
            due,
            [
                DueNotice::First {
                    threshold: NoticeThreshold::Eighty,
                    letter: NoticeLetter::Reached80,
                    repeats: false
                },
                DueNotice::First {
                    threshold: NoticeThreshold::Hundred,
                    letter: NoticeLetter::TrialStopped,
                    repeats: false
                },
            ]
        );
        let lagging = NoticeWindow {
            billable: 99_000,
            ..trial
        };
        assert_eq!(
            first(&due_notices(
                lagging,
                &[sent(NoticeThreshold::Eighty, None)]
            )),
            [NoticeThreshold::Hundred],
            "the stop flag alone owes the trial its 100 letter"
        );
    }

    #[test]
    fn thresholds_round_trip_their_stored_names() {
        for threshold in [
            NoticeThreshold::Eighty,
            NoticeThreshold::Hundred,
            NoticeThreshold::Stop,
        ] {
            assert_eq!(NoticeThreshold::parse(threshold.as_str()), Some(threshold));
        }
        assert_eq!(NoticeThreshold::parse("anomaly"), None);
        assert!(notice_point(i64::MAX, 120, i64::MAX) > i128::from(i64::MAX));
    }
}

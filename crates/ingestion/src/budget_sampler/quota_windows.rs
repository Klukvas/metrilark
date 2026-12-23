//! CP window bounds are acquired outside every journal transaction.
use chrono::{DateTime, Datelike, Months, Timelike, Utc};
use sqlx::PgPool;
use sqlx::Row as _;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuotaWindow {
    pub organization_id: Uuid,
    pub start: Option<DateTime<Utc>>,
    pub end: Option<DateTime<Utc>>,
    /// Explicit CP last window; unknown means no retention authority.
    pub last_start: Option<DateTime<Utc>>,
    pub trial: bool,
}

impl QuotaWindow {
    pub(crate) fn active(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        match (self.start, self.end) {
            (Some(start), Some(end)) if start <= now && now < end && start < end => Some(start),
            _ => None,
        }
    }

    /// The window this publication counts for the organization: the one that
    /// contains it, or — while the CP read is still behind the boundary —
    /// the one that just ended (2-38, the bridge). Its count is clipped by
    /// its own `end`, so the hours of the next window never enter it, and
    /// admission reads the new window as zero plus its own delta instead of
    /// an unknown count. Unknown or contradictory bounds publish nothing.
    pub(crate) fn published(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        match (self.start, self.end) {
            (Some(start), Some(end)) if start <= now && start < end => Some(start),
            _ => None,
        }
    }

    pub(crate) fn retention(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.active(now)?;
        let last = self.last_start?;
        if last > self.start? {
            return None;
        }
        let previous = if self.trial {
            last
        } else {
            last.checked_sub_months(Months::new(1))?
        };
        Some(previous.min(now - chrono::Duration::days(62)))
    }
}

/// Window boundaries are independent of mirror plan limits.
pub(crate) async fn load(pool: &PgPool) -> Result<Vec<QuotaWindow>, sqlx::Error> {
    let rows = sqlx::query("SELECT DISTINCT organization_id,window_start,window_end,last_window_start FROM public.organization_plan_view WHERE window_start IS NOT NULL AND window_end IS NOT NULL")
        .fetch_all(pool).await?;
    let mut windows = Vec::with_capacity(rows.len());
    for row in rows {
        let start: DateTime<Utc> = row.try_get(1)?;
        let end: DateTime<Utc> = row.try_get(2)?;
        let calendar = start.day() == 1
            && start.hour() == 0
            && start.minute() == 0
            && start.second() == 0
            && start.nanosecond() == 0
            && start.checked_add_months(Months::new(1)) == Some(end);
        let window = QuotaWindow {
            organization_id: row.try_get(0)?,
            start: Some(start),
            end: Some(end),
            last_start: row.try_get(3)?,
            trial: !calendar,
        };
        windows.push(window);
    }
    Ok(unique_windows(windows))
}

fn unique_windows(windows: impl IntoIterator<Item = QuotaWindow>) -> Vec<QuotaWindow> {
    let mut unique = BTreeMap::new();
    for window in windows {
        unique
            .entry(window.organization_id)
            .and_modify(|value: &mut Option<QuotaWindow>| {
                if value.as_ref() != Some(&window) {
                    *value = None;
                }
            })
            .or_insert(Some(window));
    }
    unique
        .into_iter()
        .map(|(organization_id, window)| {
            window.unwrap_or(QuotaWindow {
                organization_id,
                start: None,
                end: None,
                last_start: None,
                trial: false,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    fn at(y: i32, m: u32, d: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, 0, 0, 0)
            .single()
            .expect("date")
    }
    #[test]
    fn windows_expire_and_retention_preserves_sixty_two_days() {
        let window = QuotaWindow {
            organization_id: Uuid::nil(),
            start: Some(at(2026, 3, 1)),
            end: Some(at(2026, 4, 1)),
            last_start: Some(at(2026, 3, 1)),
            trial: false,
        };
        assert_eq!(window.active(at(2026, 3, 31)), window.start);
        assert_eq!(window.active(at(2026, 4, 1)), None);
        assert_eq!(window.retention(at(2026, 3, 1)), Some(at(2025, 12, 29)));
        let trial = QuotaWindow {
            start: Some(at(2026, 1, 15)),
            end: Some(at(2026, 2, 14)),
            last_start: Some(at(2026, 1, 15)),
            trial: true,
            ..window
        };
        assert_eq!(trial.active(at(2026, 2, 1)), trial.start);
        assert_eq!(trial.retention(at(2026, 6, 1)), None);
        assert_eq!(
            QuotaWindow {
                last_start: None,
                ..trial
            }
            .retention(at(2026, 6, 1)),
            None
        );
    }
    /// 2-38: `published` keeps the window after its end (the bridge), `active`
    /// does not. Unknown or contradictory bounds publish nothing either way.
    #[test]
    fn a_window_that_ended_is_published_but_no_longer_active() {
        let window = QuotaWindow {
            organization_id: Uuid::nil(),
            start: Some(at(2026, 3, 1)),
            end: Some(at(2026, 4, 1)),
            last_start: Some(at(2026, 3, 1)),
            trial: false,
        };
        for now in [at(2026, 3, 1), at(2026, 3, 31)] {
            assert_eq!(window.published(now), window.start);
            assert_eq!(window.active(now), window.start);
        }
        for now in [at(2026, 4, 1), at(2026, 5, 15)] {
            assert_eq!(window.published(now), window.start, "the bridge of 2-38");
            assert_eq!(window.active(now), None);
        }
        assert_eq!(
            window.published(at(2026, 2, 28)),
            None,
            "a window cannot be published before it starts"
        );
        assert_eq!(
            window.retention(at(2026, 4, 1)),
            None,
            "a window that ended carries no retention authority"
        );
        for broken in [
            QuotaWindow {
                start: None,
                end: None,
                ..window.clone()
            },
            QuotaWindow {
                start: Some(at(2026, 4, 1)),
                end: Some(at(2026, 3, 1)),
                ..window.clone()
            },
            QuotaWindow {
                end: None,
                ..window.clone()
            },
        ] {
            assert_eq!(broken.published(at(2026, 5, 15)), None);
            assert_eq!(broken.active(at(2026, 3, 15)), None);
        }
    }

    #[test]
    fn calendar_windows_include_leap_february_and_trial_uses_its_real_hour() {
        for (year, month, days) in [(2026, 2, 28), (2028, 2, 29), (2026, 4, 30), (2026, 1, 31)] {
            let start = at(year, month, 1);
            let end = start
                .checked_add_months(Months::new(1))
                .expect("next month");
            assert_eq!((end - start).num_days(), days);
            let window = QuotaWindow {
                organization_id: Uuid::nil(),
                start: Some(start),
                end: Some(end),
                last_start: Some(start),
                trial: false,
            };
            assert_eq!(
                window.active(end - chrono::Duration::nanoseconds(1)),
                Some(start)
            );
            assert_eq!(window.active(end), None);
        }
        let start = at(2026, 1, 15) + chrono::Duration::hours(13);
        let window = QuotaWindow {
            organization_id: Uuid::nil(),
            start: Some(start),
            end: Some(start + chrono::Duration::days(30)),
            last_start: Some(start),
            trial: true,
        };
        assert_eq!(
            window.active(start - chrono::Duration::nanoseconds(1)),
            None
        );
        assert_eq!(window.active(start), Some(start));
        assert_eq!(window.active(start + chrono::Duration::days(30)), None);
    }
}

#[cfg(test)]
mod conflict_tests {
    use super::*;

    #[test]
    fn conflicting_bounds_keep_unavailable_organization_beside_healthy_neighbor() {
        let start = DateTime::from_timestamp(0, 0).unwrap();
        let original = QuotaWindow {
            organization_id: Uuid::from_u128(1),
            start: Some(start),
            end: Some(start + chrono::Duration::days(30)),
            last_start: None,
            trial: true,
        };
        let conflicting = QuotaWindow {
            end: Some(start + chrono::Duration::days(31)),
            ..original.clone()
        };
        let healthy = QuotaWindow {
            organization_id: Uuid::from_u128(2),
            ..original.clone()
        };
        let windows = unique_windows(vec![
            original.clone(),
            conflicting,
            original,
            healthy.clone(),
        ]);
        assert_eq!(
            windows.len(),
            2,
            "a conflict cannot masquerade as CP absence"
        );
        assert_eq!(windows[0].organization_id, Uuid::from_u128(1));
        assert_eq!(windows[0].active(start), None);
        assert_eq!(windows[0].retention(start), None);
        assert_eq!(windows[1], healthy);
    }
}

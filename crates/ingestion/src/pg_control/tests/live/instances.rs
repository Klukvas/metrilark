//! Two adapter instances over one database (2-02 checks R-1 and timezone):
//! caches of different age and a restart after a timezone change decide alike.
use super::{Live, ManualClock, admin_exec, backend, primary, public, resolved, salt, salt_bytes};
use crate::decision::salt_dates;
use crate::http::{ControlPlane, Resolved};
use chrono::{DateTime, Duration, Utc};

fn versions(record: &Resolved) -> Vec<(DateTime<Utc>, i64)> {
    let mut versions: Vec<_> = record
        .context
        .tariff_versions
        .iter()
        .map(|version| (version.effective_from, version.version))
        .collect();
    versions.sort();
    versions
}

/// Every (zone, date) both records carry has the same bytes in both.
fn same_salts(a: &Resolved, b: &Resolved) -> usize {
    let mut shared = 0;
    for mine in &a.context.salts {
        if let Some(theirs) = salt(b, mine.timezone, mine.analytic_date) {
            assert_eq!(salt_bytes(mine), salt_bytes(theirs), "{mine:?}");
            shared += 1;
        }
    }
    shared
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn caches_of_different_age_close_at_the_same_stop_instant() {
    let live = Live::new("Asia/Tokyo").await;
    let stops = live.seed.trial_started_at + Duration::days(30);
    let early = ManualClock::at(stops - Duration::seconds(40));
    let late = ManualClock::at(stops - Duration::seconds(5));
    let (a_core, b_core) = (live.core(&early), live.core(&late));
    let a = resolved(a_core.lookup(&backend()).await);
    let b = resolved(b_core.lookup(&backend()).await);
    assert_eq!(a.plan.ingest_stops_at, Some(stops));
    assert_eq!(b.plan.ingest_stops_at, Some(stops));
    assert_eq!(versions(&a), versions(&b));
    assert!(same_salts(&a, &b) >= 1, "both carry today's salt");
    for (clock, core) in [(&early, &a_core), (&late, &b_core)] {
        for (at, open) in [
            (stops - Duration::microseconds(1), true),
            (stops, false),
            (stops + Duration::seconds(1), false),
        ] {
            clock.set(at);
            // The cached record, as the next request of that instance sees it.
            let served = resolved(core.lookup(&backend()).await);
            assert!(served.fresh(at) && served.plan.valid(at));
            assert_eq!(served.plan.allows(at), open, "{at}");
        }
    }
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn a_restart_after_the_zone_change_keeps_the_zone_floor_and_salt() {
    let live = Live::new("Pacific/Kiritimati").await;
    let switch = format!(
        "UPDATE public.project SET timezone_next = 'Pacific/Pago_Pago', timezone_switch_at = now() - interval '10 minutes' WHERE id = '{}'",
        live.seed.project
    );
    admin_exec(live.admin(), &switch).await;
    let clock = ManualClock::real();
    let before = primary(&live.core(&clock), &public()).await;
    let pending = before.context.timezone.pending.as_ref().expect("pending");
    assert_eq!(pending.timezone, chrono_tz::Pacific::Pago_Pago);
    assert!(
        pending.effective_at <= clock.now(),
        "reached, not materialized"
    );

    let materialize = format!(
        "UPDATE public.project SET timezone_next = NULL, timezone_switch_at = NULL WHERE id = '{}'",
        live.seed.project
    );
    admin_exec(live.admin(), &materialize).await;
    let restarted = primary(&live.core(&clock), &public()).await;
    let after = &restarted.context.timezone;
    assert_eq!(after.timezone, chrono_tz::Pacific::Pago_Pago);
    assert!(after.pending.is_none());
    let floor = pending
        .effective_at
        .with_timezone(&chrono_tz::Pacific::Kiritimati)
        .date_naive();
    assert_eq!(after.floor_date, Some(floor));
    assert_eq!(after.floor_day_start, Some(pending.effective_at));
    assert_eq!(after.effective_at, Some(pending.effective_at));

    let now = clock.now();
    let dates = salt_dates(&before.context.timezone, now);
    assert_eq!(dates, salt_dates(after, now), "same zone, date and window");
    let today = dates.first().expect("today");
    assert_eq!(today.date, floor, "a westward change keeps the floor date");
    let (old, new) = (
        salt(&before, today.zone, today.date).expect("salt before"),
        salt(&restarted, today.zone, today.date).expect("salt after"),
    );
    assert_eq!(salt_bytes(old), salt_bytes(new));
}

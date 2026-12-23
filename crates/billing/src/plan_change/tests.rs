use super::*;
use crate::catalog::plan;

fn t(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_796_000_000 + seconds, 0).expect("test timestamp")
}

struct Case {
    name: &'static str,
    state: Option<StoredState>,
    cancel_at_period_end: bool,
    period_end: i64,
    scheduled: Option<&'static str>,
    target: &'static str,
    expected: Result<(ChangeKind, bool), ChangeRefused>,
}

const fn case(
    name: &'static str,
    state: Option<StoredState>,
    target: &'static str,
    expected: Result<(ChangeKind, bool), ChangeRefused>,
) -> Case {
    Case {
        name,
        state,
        cancel_at_period_end: false,
        period_end: 86_400,
        scheduled: None,
        target,
        expected,
    }
}

fn catalog(id: &str) -> Option<CatalogPlan> {
    match id {
        "trial" => Some(plan("trial", Some(100_000), true)),
        "internal" => Some(plan("internal", None, false)),
        "paid_100k" => Some(plan("paid_100k", Some(100_000), true)),
        "paid_1m" => Some(plan("paid_1m", Some(1_000_000), true)),
        "paid_5m" => Some(plan("paid_5m", Some(5_000_000), true)),
        "paid_30m" => Some(plan("paid_30m", Some(30_000_000), false)),
        _ => None,
    }
}

use ChangeKind::{Cancel, CancelScheduledDowngrade, Downgrade, Resume, Upgrade};
use ChangeRefused::{InvalidState, NotAllowed};
use StoredState::{Active, Canceled, PastDue, Pending};

#[test]
fn plan_change_kind_table() {
    let cases = [
        case("upgrade", Some(Active), "paid_5m", Ok((Upgrade, true))),
        case(
            "downgrade",
            Some(Active),
            "paid_100k",
            Ok((Downgrade, true)),
        ),
        case("cancel", Some(Active), "cancel", Ok((Cancel, true))),
        case(
            "cancel while past due",
            Some(PastDue),
            "cancel",
            Ok((Cancel, true)),
        ),
        case(
            "switch while past due",
            Some(PastDue),
            "paid_5m",
            Err(InvalidState),
        ),
        case(
            "current plan, nothing scheduled",
            Some(Active),
            "paid_1m",
            Err(InvalidState),
        ),
        case("no subscription", None, "paid_5m", Err(InvalidState)),
        case("no subscription, cancel", None, "cancel", Err(InvalidState)),
        case("pending", Some(Pending), "paid_5m", Err(InvalidState)),
        case("canceled", Some(Canceled), "resume", Err(InvalidState)),
        case(
            "resume without cancel",
            Some(Active),
            "resume",
            Err(InvalidState),
        ),
        case(
            "trial is not bought",
            Some(Active),
            "trial",
            Err(NotAllowed(NotPurchasable::Trial)),
        ),
        case(
            "internal is not bought",
            None,
            "internal",
            Err(NotAllowed(NotPurchasable::Internal)),
        ),
        case(
            "on request",
            Some(Active),
            "paid_30m",
            Err(NotAllowed(NotPurchasable::NotSelfServe)),
        ),
        case(
            "unknown plan",
            Some(Active),
            "paid_2m",
            Err(NotAllowed(NotPurchasable::NotInCatalog)),
        ),
        Case {
            cancel_at_period_end: true,
            ..case(
                "resume before period end",
                Some(Active),
                "resume",
                Ok((Resume, true)),
            )
        },
        Case {
            cancel_at_period_end: true,
            period_end: -1,
            ..case(
                "resume after period end",
                Some(Active),
                "resume",
                Err(InvalidState),
            )
        },
        Case {
            cancel_at_period_end: true,
            ..case(
                "repeated cancel",
                Some(Active),
                "cancel",
                Ok((Cancel, false)),
            )
        },
        Case {
            cancel_at_period_end: true,
            ..case(
                "switch while canceling",
                Some(Active),
                "paid_5m",
                Err(InvalidState),
            )
        },
        Case {
            scheduled: Some("paid_100k"),
            ..case(
                "cancel scheduled downgrade",
                Some(Active),
                "paid_1m",
                Ok((CancelScheduledDowngrade, true)),
            )
        },
        Case {
            scheduled: Some("paid_100k"),
            ..case(
                "same downgrade again",
                Some(Active),
                "paid_100k",
                Ok((Downgrade, false)),
            )
        },
        Case {
            scheduled: Some("paid_100k"),
            ..case(
                "upgrade over a schedule",
                Some(Active),
                "paid_5m",
                Ok((Upgrade, true)),
            )
        },
    ];
    let current_plan = plan("paid_1m", Some(1_000_000), true);
    for case in cases {
        let current = case.state.map(|state| CurrentSubscription {
            state,
            plan: &current_plan,
            cancel_at_period_end: case.cancel_at_period_end,
            current_period_end: Some(t(case.period_end)),
            scheduled_plan_id: case.scheduled,
        });
        let target = ChangeTarget::parse(case.target);
        let target_plan = match &target {
            ChangeTarget::Plan(id) => catalog(id),
            _ => None,
        };
        let got = classify(current.as_ref(), &target, target_plan.as_ref(), t(0))
            .map(|change| (change.kind, change.calls_provider));
        assert_eq!(got, case.expected, "{}", case.name);
    }
}

#[test]
fn only_upgrade_and_cancel_need_step_up() {
    let rows = [
        (Upgrade, true, "upgrade"),
        (Cancel, true, "cancel"),
        (Downgrade, false, "downgrade"),
        (Resume, false, "resume"),
        (CancelScheduledDowngrade, false, "resume"),
    ];
    for (kind, step_up, preview) in rows {
        assert_eq!(kind.needs_step_up(), step_up, "{kind:?}");
        assert_eq!(kind.preview_kind(), preview, "{kind:?}");
    }
}

#[test]
fn each_kind_asks_the_provider_one_thing() {
    let now = DateTime::parse_from_rfc3339("2026-12-15T10:00:00Z")
        .expect("now")
        .with_timezone(&Utc);
    let window = DateTime::parse_from_rfc3339("2027-01-01T00:00:00Z")
        .expect("window")
        .with_timezone(&Utc);
    let plan_call = |plan_id: &str, timing| ProviderCall::ChangePlan {
        plan_id: plan_id.to_owned(),
        timing,
    };
    let rows = [
        (
            Upgrade,
            "paid_5m",
            Some(plan_call("paid_5m", ChangeTiming::Now)),
        ),
        (
            Downgrade,
            "paid_100k",
            Some(plan_call("paid_100k", ChangeTiming::At(window))),
        ),
        // Back to the current plan: the provider drops its schedule now.
        (
            CancelScheduledDowngrade,
            "paid_1m",
            Some(plan_call("paid_1m", ChangeTiming::Now)),
        ),
        (Cancel, "cancel", Some(ProviderCall::CancelAtPeriodEnd)),
        (Resume, "resume", Some(ProviderCall::Resume)),
        // A plan kind needs a plan target.
        (Upgrade, "cancel", None),
    ];
    for (kind, target, expected) in rows {
        let call = provider_call(kind, &ChangeTarget::parse(target), "paid_1m", now);
        assert_eq!(call, expected, "{kind:?} {target}");
    }
}

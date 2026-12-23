use super::*;
use crate::state::StoredState;
use crate::webhook::ProviderRef;

fn row(cancel_at_period_end: bool) -> SubscriptionRow {
    SubscriptionRow {
        plan_id: "paid_1m".into(),
        state: StoredState::Active,
        provider_ref: Some(ProviderRef::try_from("sub_1".to_owned()).expect("ref")),
        past_due_since: None,
        current_period_end: None,
        canceled_at: None,
        cancel_at_period_end,
        scheduled_plan_id: None,
    }
}

#[test]
fn exit_codes_are_the_restore_contract() {
    assert_eq!(Ending::Reconciled.exit_code(), 0);
    assert_eq!(Ending::ProviderUnavailable.exit_code(), 75);
    assert_eq!(Ending::Failed.exit_code(), 1);
    assert_eq!(Ending::Reconciled.as_str(), "reconciled");
    assert_eq!(Ending::ProviderUnavailable.as_str(), "provider_unavailable");
    assert_eq!(Ending::Failed.as_str(), "failed");
}

#[test]
fn only_a_refusal_means_the_provider_has_no_such_subscription() {
    assert_eq!(
        fetch_failure(Some(AdapterError::Refused)),
        FetchFailure::Missing
    );
    for error in [
        Some(AdapterError::Unavailable),
        Some(AdapterError::InvalidResponse),
        None,
    ] {
        assert_eq!(fetch_failure(error), FetchFailure::Unavailable, "{error:?}");
    }
}

#[test]
fn verdict_writes_only_a_difference_and_sees_a_resume() {
    assert_eq!(verdict(&row(false), &row(false)), Verdict::Unchanged);
    assert_eq!(
        verdict(&row(true), &row(false)),
        Verdict::Changed { resumed: true }
    );
    assert_eq!(
        verdict(&row(false), &row(true)),
        Verdict::Changed { resumed: false }
    );
    let moved = SubscriptionRow {
        plan_id: "paid_5m".into(),
        ..row(false)
    };
    assert_eq!(
        verdict(&row(false), &moved),
        Verdict::Changed { resumed: false }
    );
}

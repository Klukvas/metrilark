//! Confirmation of a verified seed window by its marker receipt, used by the
//! receiving scenarios in `seed_cases.rs` after the seed is applied.
use crate::seed_fixture::Fixture;
use metrilark_ingestion::budget_sampler::seed::{Closed, confirm_seed_window};
use metrilark_metering::WindowConsistency;
use uuid::Uuid;

/// A foreign pin is refused; the marker's own pin returns the same proof.
pub async fn confirmed_only_by_marker_pin(
    fixture: &Fixture,
    pin: Uuid,
    expected: WindowConsistency,
) {
    let mut sink = fixture.actor.clone();
    let options = crate::sampler::options();
    assert_eq!(
        confirm_seed_window(
            &options,
            &mut sink,
            &fixture.operation,
            &fixture.ledger,
            Uuid::new_v4()
        )
        .await,
        Err(Closed::Conflict)
    );
    assert_eq!(
        confirm_seed_window(
            &options,
            &mut sink,
            &fixture.operation,
            &fixture.ledger,
            pin
        )
        .await,
        Ok(expected)
    );
}

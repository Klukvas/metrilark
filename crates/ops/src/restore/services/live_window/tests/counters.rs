//! Compare the independent sampler output to the fixture's original body.
//! The actor does not tell the producer which projects or counts to return.
use super::*;
use crate::restore::{
    core::hourly_evidence::{SegmentKind, SourceSegment},
    services::{active_request, position},
    verify::ledger::{
        segment_digest,
        transport::{journal_parts, read_current_hours},
    },
};
use metrilark_metering::HourlyRow;
use sqlx::PgPool;

pub(super) async fn exercise(check: &Check, sampler: &PgPool, case: &str) {
    let baseline = check.baseline(&check.binding).unwrap();
    let mut request = active_request(&check.binding);
    request.from_hour = std::env::var("WINDOW_HOUR").unwrap().parse().unwrap();
    request.to_hour = request.from_hour + chrono::Duration::hours(1);
    let through = position(check.cut);
    let mut body = SourceSegment {
        kind: SegmentKind::TrueHourly,
        origin: OriginIdentity {
            dataset_id: request.dataset_id,
            activation_id: request.activation_id,
            epoch: request.epoch,
        },
        from_cut: None,
        to_cut: through,
        from_hour: request.from_hour,
        to_hour: request.to_hour,
        // The extra diagnostic and bot entries also consume two raw keys.
        rows: (1..=if case == "at-limit" { 19_998 } else { 513 })
            .map(|id| HourlyRow {
                organization_id: Uuid::from_u128(7),
                project_id: Uuid::from_u128(id),
                env_kind: "production".into(),
                source_class: "public_browser".into(),
                hour_utc: request.from_hour,
                billable: i64::try_from(id).unwrap(),
                diagnostic: if id == 1 { 17 } else { 0 },
            })
            .collect(),
        sha256: [0; 32],
    };
    body.sha256 = segment_digest(&request, &body);
    let mut wire = check.clone();
    wire.binding.scope.from_hour = request.from_hour;
    wire.binding.scope.to_hour = request.to_hour;
    let accept = matches!(case, "initial" | "restored" | "trailing" | "at-limit");
    protocol::exchange(&wire, sampler, body.sha256, accept, body.rows.len()).await;
    if case == "initial" {
        let mut altered = body.sha256;
        altered[0] ^= 1;
        protocol::exchange(&wire, sampler, altered, false, 0).await;
    }
    let result = read_current_hours(
        sampler,
        &baseline,
        check.status,
        &request,
        through,
        body.sha256,
    )
    .await;
    match case {
        "initial" | "trailing" | "restored" | "at-limit" => {
            let (source, status) = result.unwrap();
            assert_eq!(source.body.as_ref(), Some(&body));
            assert_eq!(status, check.expected());
            assert_eq!(
                journal_parts(&request, through, source, &status)
                    .unwrap()
                    .count(),
                body.rows.len() + 2
            );
        }
        "advanced" | "regressed" | "replica" | "different-operation" => {
            assert_eq!(result, Err(Closed::SourceChanged));
        }
        "changed-last" | "missing-last" => assert_eq!(result, Err(Closed::Conflict)),
        "too-many" => assert_eq!(result, Err(Closed::Cap)),
        "empty" => {
            assert_eq!(result, Err(Closed::Conflict));
            body.rows.clear();
            body.sha256 = segment_digest(&request, &body);
            protocol::exchange(&wire, sampler, body.sha256, true, 0).await;
            let (source, status) = read_current_hours(
                sampler,
                &baseline,
                check.status,
                &request,
                through,
                body.sha256,
            )
            .await
            .unwrap();
            assert_eq!(source.body.as_ref(), Some(&body));
            assert_eq!(status, check.expected());
        }
        "missing" | "foreign-activation" => assert!(result.is_err()),
        _ => panic!("unknown case"),
    }
    if case == "initial" {
        for delta in [-1600, 72] {
            let mut other = request.clone();
            other.from_hour += chrono::Duration::hours(delta);
            other.to_hour += chrono::Duration::hours(delta);
            assert_eq!(
                read_current_hours(
                    sampler,
                    &baseline,
                    check.status,
                    &other,
                    through,
                    body.sha256
                )
                .await,
                Err(Closed::Coverage)
            );
        }
        assert_eq!(
            read_current_hours(
                sampler,
                &baseline,
                Uuid::new_v4(),
                &request,
                through,
                body.sha256
            )
            .await,
            Err(Closed::Provenance)
        );
    }
}

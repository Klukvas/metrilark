//! Read PG and a real analytics node independently of the object fixture.
//! The baseline is a fixed held segment. The registered-node test covers
//! production of that segment from the retained files.
use super::{
    archive_http::{Archive, Fault},
    *,
};
use metrilark_metering::{
    HourlyRow, NotApplicable, OriginIdentity, WindowConsistency, restore_capture::capture_inventory,
};
use metrilark_ops::restore::{
    core::{
        adjudication::Position,
        hourly_evidence::{HeldSource, SegmentKind, SourceSegment},
    },
    cp_failover::Failover,
    verify::{
        Outcome,
        ledger::{LiveObservation, segment_digest},
    },
};
use metrilark_storage::clickhouse::AnalyticsHttp;

pub(super) fn paired() -> bool {
    (std::env::var("METRILARK_TEST_HOURS_HOST").as_deref() == Ok("isolated-linux")
        || std::env::var("METRILARK_TEST_ISOLATED_SELECTION").as_deref() == Ok("yes"))
        && std::env::var_os("METRILARK_TEST_ANALYTICS_PORT").is_some()
}

/// This second project had no restoration correction. Its events must
/// still be counted when the first project is excluded from analytics.
pub(super) async fn second_project(db: &PgPool) {
    register_control_project(db).await;
    crate::pg_rows::insert_open_usage(db, id(7), id(19), fixture_hour(12)).await;
}

pub(super) async fn register_control_project(db: &PgPool) {
    crate::pg_rows::insert_project(db, id(18), id(7)).await;
    crate::pg_rows::insert_production_environment(db, id(19), id(18)).await;
}

pub(super) fn analytics(name: &str) -> AnalyticsHttp {
    let port: u16 = std::env::var("METRILARK_TEST_ANALYTICS_PORT")
        .unwrap()
        .parse()
        .unwrap();
    AnalyticsHttp::default()
        .with_url(format!("http://127.0.0.1:{port}"))
        .with_database(name)
        .with_user("worker")
        .with_password(std::env::var("METRILARK_TEST_ANALYTICS_KEY").unwrap())
}

pub(super) async fn prior(db: &PgPool) -> NaiveDate {
    let day = fixture_day().pred_opt().unwrap();
    crate::pg_rows::insert_ledger_usage(db, id(7), id(9), fixture_hour(0) - Duration::hours(1))
        .await;
    day
}

pub(super) async fn empty_organization(db: &PgPool) {
    crate::pg_rows::insert_empty_organization(db, id(17)).await;
}

#[tokio::test]
#[ignore = "isolated PostgreSQL and ClickHouse via scripts/dev/restore_ledger_live.py"]
async fn compare_three_stores() {
    let database = Database::new().await;
    let db = &database.admin;
    let request = populated_hours(db).await;
    let day = prior(db).await;
    let cp = Failover::new(login(db, "cp_failover").await);
    let pool = login(db, "ledger_writer").await;
    let current = request.from_hour.date_naive();
    assert!(
        capture_inventory(&pool, &request, current, current)
            .await
            .is_err()
    );
    assert!(
        capture_inventory(&pool, &request, current, day)
            .await
            .is_err()
    );
    assert!(
        capture_inventory(&login(db, "cp_restore").await, &request, day, day)
            .await
            .is_err()
    );
    let active = OriginIdentity {
        dataset_id: request.dataset_id,
        activation_id: request.activation_id,
        epoch: 1,
    };
    let status = WindowConsistency::NotApplicable(NotApplicable {
        active: active.clone(),
        restore_operation_id: request.operation_id,
        status_receipt_id: id(90),
        source_identity_matches: true,
        current_identity_matches: true,
        no_new_seed_operation: true,
        organization_scope: OrganizationScope::All,
    });
    let mut segment = SourceSegment {
        kind: SegmentKind::TrueHourly,
        origin: active,
        from_cut: None,
        to_cut: Some(Position {
            txid: 150,
            seq: 150,
        }),
        from_hour: request.from_hour,
        to_hour: request.to_hour,
        sha256: [0; 32],
        rows: [(11, 13), (12, 3)]
            .into_iter()
            .map(|(h, billable)| HourlyRow {
                organization_id: id(7),
                project_id: id(8),
                env_kind: "production".into(),
                source_class: "public_browser".into(),
                hour_utc: fixture_hour(h),
                billable,
                diagnostic: 0,
            })
            .collect(),
    };
    segment.sha256 = segment_digest(&request, &segment);
    let held = HeldSource {
        body: Some(segment),
        increments: vec![],
        seed_generations: 0,
    };
    let server = Archive::start(day);
    let s3 = &server.store;
    let copy = super::archive_http::selected(&request, &[day]).await;
    let prepare = async || {
        let control = capture_inventory(&pool, &request, day, day).await.unwrap();
        LiveObservation::prepare(&cp, s3, copy.copy(), control, held.clone(), status.clone()).await
    };
    // An earlier missing day must never be dropped by looking at visible keys.
    let longer = capture_inventory(&pool, &request, day.pred_opt().unwrap(), day)
        .await
        .unwrap();
    assert!(matches!(
        Box::pin(LiveObservation::prepare(
            &cp,
            s3,
            copy.copy(),
            longer,
            held.clone(),
            status.clone()
        ))
        .await,
        Err(Outcome::Unavailable { .. })
    ));
    for mode in 0..4 {
        let control = capture_inventory(&pool, &request, day, day).await.unwrap();
        let mut source = held.clone();
        let mut window = status.clone();
        let body = source.body.as_mut().unwrap();
        let WindowConsistency::NotApplicable(na) = &mut window else {
            unreachable!()
        };
        match mode {
            0 => na.current_identity_matches = false,
            1 => body.to_cut.as_mut().unwrap().seq -= 1,
            2 => body.rows[0].billable -= 1,
            _ => body.sha256[0] ^= 1,
        }
        if mode == 1 || mode == 2 {
            body.sha256 = segment_digest(&request, body);
        }
        assert!(
            Box::pin(LiveObservation::prepare(
                &cp,
                s3,
                copy.copy(),
                control,
                source,
                window
            ))
            .await
            .is_err()
        );
    }
    let normal = analytics("normal");
    Box::pin(check_range(
        db, &pool, &cp, &normal, &request, &held, &status,
    ))
    .await;
    let original = Box::pin(prepare()).await.unwrap();
    let check = async |obs: &LiveObservation, name: &str| {
        Box::pin(obs.compare(&cp, s3, &analytics(name))).await
    };
    let details = Box::pin(original.compare(&cp, s3, &normal)).await.unwrap();
    assert_eq!(details["analytics_checked"], 2);
    assert_eq!(details["archive_days"], 1);
    assert_eq!(details["sealed_rows"], 1);
    assert_eq!(details["analytics_mismatches"], 0);
    for fault in [
        Fault::History,
        Fault::Missing,
        Fault::Changed,
        Fault::Manifest,
    ] {
        server.change(fault);
        assert!(Box::pin(prepare()).await.is_err());
        assert!(Box::pin(check(&original, "normal")).await.is_err());
    }
    server.change(Fault::None);
    assert_eq!(Box::pin(check(&original, "normal")).await.unwrap(), details);
    assert!(matches!(
        Box::pin(check(&original, "drift")).await,
        Err(Outcome::Failed {
            code: "ledger_clickhouse_mismatch",
            ..
        })
    ));
    assert!(matches!(
        Box::pin(check(&original, "unavailable")).await,
        Err(Outcome::Unavailable {
            code: "ledger_clickhouse_read"
        })
    ));
    empty_organization(db).await;
    assert!(matches!(
        Box::pin(check(&original, "normal")).await,
        Err(Outcome::Unavailable {
            code: "ledger_organization_inventory"
        })
    ));
    let extended = Box::pin(prepare()).await.unwrap();
    assert_eq!(extended.inventory().organizations.len(), 2);
    assert_eq!(Box::pin(check(&extended, "normal")).await.unwrap(), details);
    assert!(matches!(
        Box::pin(check(&extended, "foreign")).await,
        Err(Outcome::Failed {
            code: "ledger_clickhouse_mismatch",
            ..
        })
    ));
    // Outside-window exclusions cannot narrow the check. A current gap
    // excludes its project alone, leaving the other hour comparable.
    for hour in [10, 12, 12, 13] {
        let from = fixture_hour(hour);
        crate::pg_rows::insert_data_gap(db, id(8), id(9), from).await;
    }
    let partial = Box::pin(prepare()).await.unwrap();
    let input = partial.inventory();
    assert_ne!(input.scope_pin, extended.inventory().scope_pin);
    assert_eq!(input.exclusions.len(), 1);
    assert_eq!(input.exclusions[0].project_id, Some(id(8)));
    assert_eq!(
        Box::pin(check(&partial, "drift")).await.unwrap()["analytics_checked"],
        1
    );
    assert!(Box::pin(check(&partial, "foreign")).await.is_err());
    crate::pg_rows::set_ledger_units(db, fixture_hour(0) - Duration::hours(1), 6).await;
    assert!(matches!(
        Box::pin(prepare()).await,
        Err(Outcome::Failed {
            code: "ledger_archive_mismatch",
            ..
        })
    ));
    pool.close().await;
}

async fn check_range(
    db: &PgPool,
    pool: &PgPool,
    cp: &Failover,
    normal: &AnalyticsHttp,
    request: &metrilark_metering::HourlyEvidenceRequest,
    held: &HeldSource,
    status: &WindowConsistency,
) {
    let day = fixture_day().pred_opt().unwrap();
    let middle = day.pred_opt().unwrap();
    let from = middle.pred_opt().unwrap();
    for prior in [from, middle] {
        let hour = prior.and_hms_opt(23, 0, 0).unwrap().and_utc();
        crate::pg_rows::insert_ledger_usage(db, id(7), id(9), hour).await;
    }
    let three = Archive::days(vec![from, middle, day]);
    let copy = super::archive_http::selected(request, &[from, middle, day]).await;
    let read_three = async || {
        let control = capture_inventory(pool, request, from, day).await.unwrap();
        LiveObservation::prepare(
            cp,
            &three.store,
            copy.copy(),
            control,
            held.clone(),
            status.clone(),
        )
        .await
    };
    let complete = Box::pin(read_three()).await.unwrap();
    let compare = async || Box::pin(complete.compare(cp, &three.store, normal)).await;
    let all = Box::pin(compare()).await.unwrap();
    assert_eq!(all["archive_days"], 3);
    assert_eq!(all["sealed_rows"], 3);
    for missing in [from, middle, day] {
        three.change(Fault::AbsentDay(missing));
        assert!(Box::pin(read_three()).await.is_err());
        assert!(Box::pin(compare()).await.is_err());
    }
    three.change(Fault::None);
    assert_eq!(Box::pin(compare()).await.unwrap(), all);
}

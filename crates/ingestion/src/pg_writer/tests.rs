use super::*;
use crate::journal_pg::Persistence as EnginePersistence;

fn persisted(persistence: EnginePersistence) -> EngineError {
    EngineError::AckDeadline { persistence }
}

#[test]
fn every_engine_error_maps_onto_the_same_reason_name() {
    let samples = [
        EngineError::InvalidRequest("x"),
        EngineError::InvalidPlan("x"),
        EngineError::BeginDeadline,
        EngineError::PoolExhausted,
        EngineError::KeyLockTimeout {
            business_keys: false,
        },
        EngineError::KeyLockTimeout {
            business_keys: true,
        },
        EngineError::DdlLockTimeout,
        EngineError::RoleTimeout { sqlstate: "57014" },
        EngineError::TransactionDeadline,
        persisted(EnginePersistence::NotWritten),
        persisted(EnginePersistence::Unknown),
        persisted(EnginePersistence::CommittedWithoutAck),
        EngineError::CommitUnknown,
        EngineError::ConnectionLost,
        EngineError::PartitionMissing,
        EngineError::AdmissionClosed,
        EngineError::EpochChanged { actual: 4 },
        EngineError::SessionInvariant("x"),
        EngineError::CrashRecovery,
        EngineError::NoPrimary,
        EngineError::JournalUnavailable { sqlstate: None },
        EngineError::LsnBarrier {
            persistence: EnginePersistence::NotWritten,
        },
        EngineError::LsnBarrier {
            persistence: EnginePersistence::CommittedWithoutAck,
        },
        EngineError::StandbyLsnUnavailable {
            persistence: EnginePersistence::NotWritten,
        },
        EngineError::BarrierFailed { sqlstate: None },
    ];
    for error in samples {
        let disposition = error.disposition();
        let mapped = from_engine(&error);
        let WriteError::Unavailable {
            reason: cause,
            persistence: kept,
        } = mapped
        else {
            panic!("engine errors are 503");
        };
        assert_eq!(format!("{cause:?}"), format!("{:?}", disposition.reason));
        assert_eq!(
            format!("{kept:?}"),
            format!("{:?}", disposition.persistence)
        );
        assert_eq!(
            cause.class().base_seconds(),
            disposition.reason.class().base_seconds()
        );
    }
}

#[tokio::test]
async fn a_transaction_epoch_mismatch_stays_refused_when_the_epoch_changes_back() {
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use uuid::Uuid;
    let pool = PgPoolOptions::new().connect_lazy_with(PgConnectOptions::new());
    let writer =
        PgJournalWriter::pending_checked(PgJournalEngine::new(pool), ExpectedEpoch::Required(3));
    let origin = JournalOrigin {
        dataset_id: Uuid::nil(),
        activation_id: Uuid::nil(),
        epoch: 3,
    };
    writer
        .origin
        .settle(|| async { Ok(origin) })
        .await
        .expect("pin");
    let mismatch = EpochError::Mismatch {
        expected: 3,
        actual: 4,
    };
    // The transaction saw epoch 4; journal_meta is already back to 3.
    let result = respond(writer.after_engine(Err(WriteFailure::Engine(
        EngineError::EpochChanged { actual: 4 },
    ))));
    assert!(matches!(
        result,
        Err(WriteError::Unavailable {
            reason: UnavailableReason::AuthorityInconsistent,
            persistence: Persistence::NotWritten
        })
    ));
    assert_eq!(writer.epoch_refusal(), Some(mismatch));
    // A public write after the epoch returns to 3 must refuse before any I/O.
    assert!(matches!(
        writer.write(empty_input()).await,
        Err(WriteError::Unavailable {
            reason: UnavailableReason::AuthorityInconsistent,
            persistence: Persistence::NotWritten,
        })
    ));
    assert_eq!(writer.epoch_refusal(), Some(mismatch));
}

/// The public write must reach the engine through the path that keeps the
/// epoch the transaction saw: the public engine API reports it as
/// `AdmissionClosed`, which latches nothing.
#[cfg(feature = "test-hooks")]
#[tokio::test]
async fn a_public_write_latches_the_epoch_its_transaction_observed() {
    use crate::journal_pg::{Deadlines, TestHooks};
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use uuid::Uuid;
    let pool = PgPoolOptions::new().connect_lazy_with(PgConnectOptions::new());
    let hooks = TestHooks {
        failure_before_begin: Some(EngineError::EpochChanged { actual: 4 }),
        ..TestHooks::default()
    };
    let engine = PgJournalEngine::with_test_hooks(pool, Deadlines::PRODUCTION, hooks);
    let writer = PgJournalWriter::pending_checked(engine, ExpectedEpoch::Required(3));
    let origin = JournalOrigin {
        dataset_id: Uuid::nil(),
        activation_id: Uuid::nil(),
        epoch: 3,
    };
    writer
        .origin
        .settle(|| async { Ok(origin) })
        .await
        .expect("pin");
    assert!(matches!(
        writer.write(empty_input()).await,
        Err(WriteError::Unavailable {
            reason: UnavailableReason::AuthorityInconsistent,
            persistence: Persistence::NotWritten,
        })
    ));
    assert_eq!(
        writer.epoch_refusal(),
        Some(EpochError::Mismatch {
            expected: 3,
            actual: 4,
        })
    );
}

#[tokio::test]
async fn unrelated_engine_refusals_do_not_latch_an_epoch_mismatch() {
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    for expected in [
        ExpectedEpoch::Required(3),
        ExpectedEpoch::DevelopmentUnchecked,
    ] {
        let pool = PgPoolOptions::new().connect_lazy_with(PgConnectOptions::new());
        let writer = PgJournalWriter::pending_checked(PgJournalEngine::new(pool), expected);
        let mut causes = vec![EngineError::AdmissionClosed, EngineError::NoPrimary];
        if expected == ExpectedEpoch::DevelopmentUnchecked {
            causes.push(EngineError::EpochChanged { actual: 4 });
        }
        for cause in causes {
            assert!(matches!(
                writer.after_engine(Err(WriteFailure::Engine(cause))),
                Err(WriteFailure::Engine(_))
            ));
            assert_eq!(writer.epoch_refusal(), None);
        }
    }
}

fn empty_input() -> WriteInput {
    use crate::journal::{
        AuthorizedTenant, BudgetSnapshot, Coverage, DurabilityMode, EnvKind, IngestContext,
        TimezoneState, VisitorInput,
    };
    use crate::ua::{DeviceType, ParsedUa};
    use uuid::Uuid;
    let now = chrono::Utc::now();
    let coverage = Coverage {
        from: now,
        until: now + chrono::Duration::days(1),
    };
    WriteInput {
        body_completed: tokio::time::Instant::now(),
        tenant: AuthorizedTenant {
            organization_id: Uuid::nil(),
            project_id: Uuid::nil(),
            environment_id: Uuid::nil(),
            env_kind: EnvKind::Production,
            source_class: Class::TrustedServer,
            generation: 1,
        },
        context: Arc::new(IngestContext {
            cp_version: 1,
            cp_valid_until: coverage.until,
            ingest_paused_at: None,
            coverage: coverage.clone(),
            config_version: 1,
            settings: Default::default(),
            tariff_versions: vec![],
            timezone: TimezoneState {
                timezone: chrono_tz::UTC,
                floor_date: None,
                floor_day_start: None,
                effective_at: None,
                pending: None,
            },
            salts: vec![],
            budgets: BudgetSnapshot {
                coverage,
                available_record_bytes: 1,
                available_event_keys: 1,
                available_business_keys: 1,
                durability: DurabilityMode::Synchronous,
            },
            step6: None,
            current_kid: 1,
        }),
        visitor_input: VisitorInput::new(
            None,
            None,
            ParsedUa {
                browser_family: None,
                browser_major: None,
                os_family: None,
                os_major: None,
                device_type: DeviceType::Unknown,
            },
        ),
        candidates: vec![],
        diagnostic: false,
    }
}

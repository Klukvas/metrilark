use super::*;

#[tokio::test]
async fn pending_commit_cancellation_error_and_timeout_keep_usage_until_a_newer_cut() {
    use crate::journal_pg::{CountedBoundary, LocalDelta, QuotaCell};
    let cell = QuotaCell {
        organization_id: uuid::Uuid::nil(),
        env_kind: 1,
        source_class: 2,
        bill_class: 1,
    };
    for failure in ["cancel", "error", "timeout"] {
        let delta = LocalDelta::default();
        let pending = PendingCommit {
            delta: delta.clone(),
            epoch: 2,
            txid: 42,
            cells: vec![cell],
            accepted_at: Utc::now(),
        };
        let (entered, ready) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let _pending = pending;
            entered.send(()).unwrap();
            match failure {
                "cancel" => std::future::pending::<()>().await,
                "timeout" => {
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_millis(1),
                        std::future::pending::<()>(),
                    )
                    .await;
                }
                _ => {} // lost wire reply: unknown COMMIT outcome
            }
        });
        ready.await.unwrap();
        if failure == "cancel" {
            // In-flight requests do not reserve quota; drop adds conservative usage.
            assert!(
                delta
                    .uncounted(CountedBoundary {
                        epoch: 2,
                        txid: None
                    })
                    .unwrap()
                    .is_empty()
            );
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        } else {
            task.await.unwrap();
        }
        for txid in [None, Some(42)] {
            assert_eq!(
                delta.uncounted(CountedBoundary { epoch: 2, txid }).unwrap()[&cell],
                1
            );
        }
        assert!(
            delta
                .uncounted(CountedBoundary {
                    epoch: 2,
                    txid: Some(43)
                })
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn a_privacy_close_does_not_hide_a_foreign_active_epoch() {
    let origin = JournalOrigin {
        dataset_id: uuid::Uuid::nil(),
        activation_id: uuid::Uuid::nil(),
        epoch: 3,
    };
    let mut session = sql::Session {
        dataset_id: origin.dataset_id,
        activation_id: origin.activation_id,
        epoch: 4,
        phase: "active".into(),
        backend_pid: 1,
        session_user: "ingest_writer".into(),
        settings: sql::SESSION_SETTINGS.map(|(name, value)| (name, value.into())),
        published_degraded: false,
        admission_closed: true,
    };
    assert_eq!(
        check_admission(&session, origin),
        Err(EngineError::EpochChanged { actual: 4 })
    );
    session.admission_closed = false;
    assert_eq!(
        check_admission(&session, origin),
        Err(EngineError::EpochChanged { actual: 4 })
    );
    session.epoch = 3;
    assert_eq!(check_admission(&session, origin), Ok(()));
    session.admission_closed = true;
    assert_eq!(
        check_admission(&session, origin),
        Err(EngineError::AdmissionClosed)
    );
    session.epoch = 4;
    session.phase = "pending".into();
    assert_eq!(
        check_admission(&session, origin),
        Err(EngineError::AdmissionClosed)
    );
}

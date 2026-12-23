//! Initial CP `ledger_cursor` from the journal's e1 bootstrap receipt
//! (`public.ledger_cursor_bootstrap`, migration 202612100003).

use super::fixture::{connect_control, meta_origin};
use super::{pools, prepare_bases};
use metrilark_metering::{CpError, CycleError};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

const BOOTSTRAP: &str = "SELECT public.ledger_cursor_bootstrap($1, $2, $3::text::jsonb)";

struct Receipt {
    id: Uuid,
    sha256: Vec<u8>,
    body: String,
}

/// The receipt `journal.bootstrap_dataset()` stored in the same transaction as journal_meta.
async fn journal_receipt(journal_admin: &mut PgConnection) -> Receipt {
    let row = sqlx::query(
        "SELECT receipt_id, receipt_sha256, receipt_body::text FROM journal.dataset_bootstrap_receipt",
    )
    .fetch_one(&mut *journal_admin)
    .await
    .expect("bootstrap receipt of the journal");
    Receipt {
        id: row.get(0),
        sha256: row.get(1),
        body: row.get(2),
    }
}

async fn bootstrap(control: &mut PgConnection, receipt: &Receipt) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(BOOTSTRAP)
        .bind(receipt.id)
        .bind(&receipt.sha256)
        .bind(&receipt.body)
        .fetch_one(&mut *control)
        .await
}

fn sqlstate(error: &sqlx::Error) -> String {
    error
        .as_database_error()
        .and_then(|database| database.code())
        .map(|code| code.into_owned())
        .unwrap_or_default()
}

/// An empty control plane: no cursor and no ledger history beside it.
async fn clear_ledger_state(control_admin: &mut PgConnection) {
    for statement in [
        "DELETE FROM usage_adjustment",
        "DELETE FROM usage_open",
        "DELETE FROM usage_ledger",
        "DELETE FROM ledger_cursor",
        "DELETE FROM ledger_ordinary_seal_violation",
        "DELETE FROM ledger_ordinary_seal",
        "DELETE FROM ledger_rebase_operation",
    ] {
        sqlx::query(statement)
            .execute(&mut *control_admin)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }
}

async fn cursor_row(control_admin: &mut PgConnection) -> (Uuid, Uuid, i32, Option<i64>, bool) {
    let row = sqlx::query(
        "SELECT dataset_id, activation_id, epoch, txid, sealed_until IS NULL FROM ledger_cursor",
    )
    .fetch_one(&mut *control_admin)
    .await
    .expect("ledger_cursor row");
    (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4))
}

/// The same receipt with `epoch` replaced and a digest that matches the new body.
async fn receipt_with_epoch(
    control_admin: &mut PgConnection,
    receipt: &Receipt,
    epoch: i32,
) -> Receipt {
    let row = sqlx::query(
        "SELECT b::text, sha256(convert_to(b::text, 'UTF8')) \
         FROM (SELECT jsonb_set($1::text::jsonb, '{epoch}', to_jsonb($2::integer)) AS b) forged",
    )
    .bind(&receipt.body)
    .bind(epoch)
    .fetch_one(&mut *control_admin)
    .await
    .expect("forged receipt");
    Receipt {
        id: receipt.id,
        body: row.get(0),
        sha256: row.get(1),
    }
}

#[tokio::test]
#[ignore = "needs METRILARK_LEDGER_CYCLE_*; journal-schema via journal_ledger.py"]
async fn cursor_bootstrap_from_journal_receipt_starts_the_ledger() {
    let (mut journal_admin, mut control_admin, dataset_id, activation_id, _) =
        prepare_bases().await;
    clear_ledger_state(&mut control_admin).await;
    let pools = pools().await;
    let missing = pools.run_once().await.expect_err("no cursor yet");
    assert!(
        matches!(missing, CycleError::Cp(CpError::MissingCursor)),
        "before bootstrap the cycle has no cursor, got {missing:?}"
    );

    let receipt = journal_receipt(&mut journal_admin).await;
    assert!(
        bootstrap(&mut control_admin, &receipt)
            .await
            .expect("bootstrap"),
        "the first bootstrap creates the cursor"
    );
    let (dataset, activation, epoch, txid, unsealed) = cursor_row(&mut control_admin).await;
    assert_eq!((dataset, activation, epoch), (dataset_id, activation_id, 1));
    assert_eq!(
        meta_origin(&mut journal_admin).await,
        (dataset, activation, epoch)
    );
    assert_eq!(
        (txid, unsealed),
        (None, true),
        "bottom cursor, nothing sealed"
    );

    pools
        .run_once()
        .await
        .expect("the first ledger cycle after bootstrap");

    assert!(
        !bootstrap(&mut control_admin, &receipt)
            .await
            .expect("repeat"),
        "a repeated bootstrap changes nothing"
    );
    let (dataset, activation, epoch, _, _) = cursor_row(&mut control_admin).await;
    assert_eq!((dataset, activation, epoch), (dataset_id, activation_id, 1));
}

#[tokio::test]
#[ignore = "needs METRILARK_LEDGER_CYCLE_*; journal-schema via journal_ledger.py"]
async fn cursor_bootstrap_refuses_other_epochs_and_foreign_callers() {
    let (mut journal_admin, mut control_admin, _, _, _) = prepare_bases().await;
    clear_ledger_state(&mut control_admin).await;
    let receipt = journal_receipt(&mut journal_admin).await;

    let epoch2 = receipt_with_epoch(&mut control_admin, &receipt, 2).await;
    let error = bootstrap(&mut control_admin, &epoch2)
        .await
        .expect_err("receipt epoch 2");
    assert_eq!(sqlstate(&error), "22023", "{error}");
    let tampered = Receipt {
        sha256: vec![0; 32],
        ..journal_receipt(&mut journal_admin).await
    };
    let error = bootstrap(&mut control_admin, &tampered)
        .await
        .expect_err("digest mismatch");
    assert_eq!(sqlstate(&error), "22023", "{error}");
    let mut writer = connect_control("ledger_writer").await;
    let error = bootstrap(&mut writer, &receipt)
        .await
        .expect_err("runtime role");
    assert_eq!(sqlstate(&error), "42501", "{error}");
    let empty: i64 = sqlx::query_scalar("SELECT count(*) FROM ledger_cursor")
        .fetch_one(&mut control_admin)
        .await
        .expect("count");
    assert_eq!(empty, 0, "a refused bootstrap writes nothing");

    // A cursor already in another epoch is never moved back by a bootstrap.
    bootstrap(&mut control_admin, &receipt)
        .await
        .expect("bootstrap");
    sqlx::query("UPDATE ledger_cursor SET epoch = 2 WHERE epoch >= 0")
        .execute(&mut control_admin)
        .await
        .expect("cursor to epoch 2");
    let error = bootstrap(&mut control_admin, &receipt)
        .await
        .expect_err("cursor in epoch 2");
    assert_eq!(sqlstate(&error), "55000", "{error}");
    let (_, _, epoch, _, _) = cursor_row(&mut control_admin).await;
    assert_eq!(epoch, 2, "the refused bootstrap left the cursor alone");

    // A lost cursor beside ledger history is a restore case, not a bootstrap.
    clear_ledger_state(&mut control_admin).await;
    sqlx::query(
        "INSERT INTO usage_open (organization_id,environment_id,env_kind,source_class,bill_class,\
         tariff_rules_version,hour_utc,units) VALUES ($1,$2,'production','public_browser',\
         'billable',1,date_trunc('hour', now()),1)",
    )
    .bind(super::fixture::FIXTURE_ORG)
    .bind(super::fixture::FIXTURE_ENVIRONMENT)
    .execute(&mut control_admin)
    .await
    .expect("usage without cursor");
    let error = bootstrap(&mut control_admin, &receipt)
        .await
        .expect_err("usage without cursor");
    assert_eq!(sqlstate(&error), "55000", "{error}");
    clear_ledger_state(&mut control_admin).await;
}

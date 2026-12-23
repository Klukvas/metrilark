//! Real prebind refusal tests. The fixture runner serializes these tests.
use super::fixture::{control_options, ingest_command, journal_admin};
use metrilark_testkit::Process;
use sqlx::{PgPool, Row};

fn refuses(epoch: Option<i32>, code: &str) {
    let (mut command, key) = ingest_command(None);
    if let Some(epoch) = epoch {
        command.env("METRILARK__INGEST__JOURNAL_EPOCH", epoch.to_string());
    }
    let mut process = Process::spawn(command);
    let status = process.wait();
    let stdout = process.stdout();
    let stderr = process.stderr();
    std::fs::remove_file(key).expect("remove fixture key");
    assert_eq!(status.code(), Some(78), "{stdout} {stderr}");
    assert!(stderr.contains(code), "{stderr}");
    assert!(stdout.contains(&format!("\"code\":\"{code}\"")), "{stdout}");
    assert!(!stdout.contains("\"message\":\"listening\""), "{stdout}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/journal_e3.py"]
async fn mismatched_epoch_refuses_before_binding() {
    let journal = journal_admin().await;
    let epoch: i32 =
        sqlx::query_scalar("SELECT epoch FROM journal.journal_meta WHERE phase='active'")
            .fetch_one(&journal)
            .await
            .expect("active epoch");
    refuses(Some(epoch + 1), "journal_epoch_mismatch");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/journal_e3.py"]
async fn no_active_meta_refuses_before_binding() {
    let journal = journal_admin().await;
    let original = sqlx::query("SELECT phase, operation_id FROM journal.journal_meta")
        .fetch_one(&journal)
        .await
        .expect("meta");
    let phase: String = original.get("phase");
    let operation: Option<uuid::Uuid> = original.get("operation_id");
    // Pending requires an operation id even for the bootstrap generation.
    sqlx::query(
        "UPDATE journal.journal_meta SET phase='pending', operation_id=COALESCE(operation_id,$1)",
    )
    .bind(uuid::Uuid::new_v4())
    .execute(&journal)
    .await
    .expect("pending");
    let outcome = tokio::spawn(async {
        refuses(None, "journal_no_active_meta");
    })
    .await;
    sqlx::query("UPDATE journal.journal_meta SET phase=$1, operation_id=$2")
        .bind(phase)
        .bind(operation)
        .execute(&journal)
        .await
        .expect("restore meta");
    if let Err(error) = outcome {
        std::panic::resume_unwind(error.into_panic());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the fixture of scripts/ci/journal_e3.py"]
async fn logged_salt_storage_refuses_before_binding() {
    let control = PgPool::connect_with(control_options("postgres"))
        .await
        .expect("control admin");
    sqlx::query("ALTER TABLE public.visitor_salt SET LOGGED")
        .execute(&control)
        .await
        .expect("logged salt");
    let outcome = tokio::spawn(async {
        refuses(None, "ingest_salt_not_unlogged");
    })
    .await;
    sqlx::query("ALTER TABLE public.visitor_salt SET UNLOGGED")
        .execute(&control)
        .await
        .expect("restore unlogged salt");
    if let Err(error) = outcome {
        std::panic::resume_unwind(error.into_panic());
    }
}

//! The paged audit history keeps its original JSON digest, a replay needs
//! its confirmation, and the hourly chain checks the ledger on every page.
use super::*;

#[test]
fn paged_history_preserves_the_original_json_digest() -> Result<(), FailoverError> {
    let row = |i: u128| Row {
        id: Uuid::from_u128(i + 1),
        at: DateTime::UNIX_EPOCH,
        action: "restore.run".into(),
        details: json!({"step":if i.is_multiple_of(2) {"5"}else{"9"},"operation":i as u64,
            "result":{"note":"строка с \"кавычками\"","values":[null, true, i as u64]}}),
        operator: true,
    };
    let mut pages = Pages::default();
    for part in [0..1, 1..257, 257..513, 513..514] {
        for record in part.map(row) {
            pages.append(record)?;
        }
    }
    let all: Vec<_> = (0..514).map(row).collect();
    let mut hash = Sha256::new();
    assert!(serde_json::to_writer(&mut hash, &all).is_ok());
    let (rows, history) = pages.finish()?;
    let expected: [u8; 32] = hash.finalize().into();
    assert_eq!(history.digest, expected);
    assert_eq!(rows.len(), all.len());
    for (r, original) in rows.iter().zip(&all) {
        assert_eq!(r.details["operation"], original.details["operation"]);
        if original.step() == Some("5") {
            assert!(r.details.get("result").is_none());
        } else {
            assert!(r == original);
        }
    }

    Ok(())
}

#[test]
fn replay_requires_confirmation_even_with_only_one_marker() -> Result<(), FailoverError> {
    for (step, result, pending) in [
        (
            "7",
            json!({"observation":{"replay_through":{"seq":202}}}),
            true,
        ),
        ("9", json!({"stage":{"kind":"replay_pending"}}), true),
        ("9.retained", json!({}), true),
        ("7", json!({"observation":{"replay_through":null}}), false),
        ("9", json!({"stage":{"kind":"applied"}}), false),
    ] {
        let mut pages = Pages::default();
        pages.append(Row {
            id: Uuid::from_u128(1),
            at: DateTime::UNIX_EPOCH,
            action: "restore.run".into(),
            details: json!({"step":step,"result":result}),
            operator: true,
        })?;
        assert_eq!(pages.finish()?.1.replay_pending, pending);
    }
    Ok(())
}

#[test]
fn hourly_history_never_accepts_a_positive_ledger_check_on_another_page()
-> Result<(), FailoverError> {
    let row = |id, step: &str, result: Value| Row {
        id: Uuid::from_u128(id),
        at: DateTime::UNIX_EPOCH,
        action: "restore.run".into(),
        details: json!({"step":step,"result":result}),
        operator: true,
    };
    let run = |outcome: &str, hourly: bool| {
        let mut pages = Pages::default();
        pages.append(row(
            1,
            "15",
            json!({"verified":false,"checks":[{"check":"ledger","outcome":outcome}]}),
        ))?;
        if hourly {
            pages.append(row(2, "9.hours", json!({})))?;
        }
        pages.finish()
    };
    let (rows, history) = run("unavailable", true)?;
    assert!(history.hourly);
    assert!(rows[0].result().get("checks").is_none());
    assert_ne!(history.digest, run("failed", true)?.1.digest);
    assert!(run("passed", true).is_err());
    assert!(!run("passed", false)?.1.hourly);
    Ok(())
}

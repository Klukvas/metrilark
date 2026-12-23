//! Private supervisor response fixture. The separate Linux service test
//! produces the same record from authenticated sockets.
use super::*;
use metrilark_ops::restore::verify::ledger::transport::LiveCheckpoint;

pub(in super::super) fn plan() -> ArchivePlan {
    ArchivePlan {
        days: vec![crate::archived_day()],
        totals: BTreeMap::from([(id(0xdead), 5)]),
    }
}

#[derive(Serialize)]
struct Reply<'a> {
    version: u8,
    operation: &'a Operation,
    exposure: ReceiptRef,
    status: Uuid,
    scope: [u8; 32],
    pair: &'a Receipt,
}

pub(super) async fn exercise(
    admin: &PgPool,
    operation: &Operation,
    exposure: ReceiptRef,
    status: Uuid,
    pair: &Receipt,
    snapshot: &LedgerSnapshot,
    endpoint: Endpoint<'_>,
) {
    let input = inventory(snapshot);
    let scope = input.scope_pin;
    let cp = Failover::new(login(admin, "cp_failover").await);
    let id = operation.operation_id;
    let bytes = serde_json::to_vec(&Reply {
        version: 1,
        operation,
        exposure,
        status,
        scope,
        pair,
    })
    .unwrap();
    let sha256: [u8; 32] = Sha256::new()
        .chain_update(b"metrilark-live-pair-v1\0")
        .chain_update(&bytes)
        .finalize()
        .into();
    let pin = ReceiptRef {
        id: derived_uuid("metrilark-live-pair-v1", &[&hex(&sha256)]),
        sha256,
    };
    let exact = LiveCheckpoint::resume(&bytes, pin, operation, exposure, status, scope).unwrap();
    #[derive(Serialize)]
    struct Response<'a> {
        step: &'static str,
        proof: Proof<'a>,
    }
    #[derive(Serialize)]
    struct Proof<'a> {
        checkpoint: &'a str,
        pin: ReceiptRef,
    }
    let fault = env::var("METRILARK_TEST_HOURS_FAULT").ok();
    let mut reply_pin = pin;
    if fault.as_deref() == Some("changed") {
        reply_pin.sha256[0] ^= 1;
    }
    let mut buffer = vec![];
    frame(
        &mut buffer,
        &Response {
            step: "Hours",
            proof: Proof {
                checkpoint: std::str::from_utf8(&bytes).unwrap(),
                pin: reply_pin,
            },
        },
    );
    fs::write("hours.frame", buffer).unwrap();
    let plan = plan();
    let calls = || fs::read_to_string("calls").unwrap();
    let previous = calls();
    assert!(
        cp.resume_live_hours_on(id, Some(&plan), endpoint)
            .await
            .is_err()
    );
    assert!(
        cp.check_live_hours_on(id, None, &input, endpoint)
            .await
            .is_err()
    );
    assert!(
        cp.check_live_hours_on(Uuid::new_v4(), Some(&plan), &input, endpoint)
            .await
            .is_err()
    );
    let mut bad = inventory(snapshot);
    bad.archive_digests.clear();
    assert!(
        cp.check_live_hours_on(id, Some(&plan), &bad, endpoint)
            .await
            .is_err()
    );
    assert_eq!(calls(), previous);
    if let Some(case) = fault {
        Box::pin(interrupt(&cp, admin, endpoint, &input, &plan, &case)).await;
        return;
    }
    let first = cp
        .check_live_hours_on(id, Some(&plan), &input, endpoint)
        .await
        .unwrap();
    assert_eq!(first, exact);
    assert_eq!(calls(), format!("{previous}Hours\n"));
    let restarted = Failover::new(login(admin, "cp_failover").await);
    let again = async || {
        restarted
            .check_live_hours_on(id, Some(&plan), &input, endpoint)
            .await
    };
    assert_eq!(first, again().await.unwrap());
    assert_eq!(first.encode().unwrap(), (bytes, pin));
    assert!(calls().ends_with("Hours\nReadHours\n"));
    let cold = async || {
        restarted
            .resume_live_hours_on(id, Some(&plan), endpoint)
            .await
    };
    assert_eq!(cold().await.unwrap(), first);
    assert!(
        restarted
            .resume_live_hours_on(id, None, endpoint)
            .await
            .is_err()
    );
    let mut different = inventory(snapshot);
    different.scope_pin[0] ^= 1;
    assert!(
        cp.check_live_hours_on(id, Some(&plan), &different, endpoint)
            .await
            .is_err()
    );
    let mut changed = inventory(snapshot);
    changed.organizations.insert(Uuid::new_v4());
    assert!(
        cp.check_live_hours_on(id, Some(&plan), &changed, endpoint)
            .await
            .is_err()
    );
    for fault in ["ReadHours-cut", "ReadHours-exit", "ReadHours-extra"] {
        fs::write("fault", fault).unwrap();
        assert!(again().await.is_err());
        assert!(cold().await.is_err());
    }
    fs::write("fault", "none").unwrap();
    assert_eq!(first, again().await.unwrap());
    let query =
        "SELECT id,details FROM operator_event WHERE details->>'step'='9.hours' ORDER BY id";
    let rows: Vec<(Uuid, Value)> = sqlx::query_as(query).fetch_all(admin).await.unwrap();
    assert_eq!(rows.len(), 2);
    for (index, field) in [
        (0, "pause"),
        (0, "applied"),
        (0, "prior"),
        (0, "manifest"),
        (0, "organizations"),
        (0, "scope"),
        (1, "reservation_digest"),
        (1, "reservation"),
        (1, "checkpoint"),
        (1, "pin"),
    ] {
        let (key, original) = &rows[index];
        let mut bad = original.clone();
        bad["result"][field] = if original["result"][field].is_array() {
            json!(vec![19u8; 32])
        } else {
            json!(Uuid::new_v4())
        };
        for value in [&bad, original] {
            sqlx::query("UPDATE operator_event SET details=$1 WHERE id=$2")
                .bind(value)
                .bind(key)
                .execute(admin)
                .await
                .unwrap();
            assert_eq!(again().await.is_ok(), value == original);
            if value != original {
                assert!(cold().await.is_err());
            }
        }
    }
    // A reply lost before publication in CP cannot be retroactively
    // attested by reading the two actor files.
    sqlx::query("DELETE FROM operator_event WHERE id=$1")
        .bind(rows[1].0)
        .execute(admin)
        .await
        .unwrap();
    assert!(again().await.is_err());
    assert!(cold().await.is_err());
    assert_eq!(calls().lines().filter(|s| *s == "Hours").count(), 1);
    cp.pause_for_restore("restore_test").await.unwrap();
    assert!(again().await.is_err());
}

async fn interrupt(
    cp: &Failover,
    admin: &PgPool,
    endpoint: Endpoint<'_>,
    input: &Inventory,
    plan: &ArchivePlan,
    case: &str,
) {
    let id = input.request.operation_id;
    let check = async || {
        cp.check_live_hours_on(id, Some(plan), input, endpoint)
            .await
    };
    let records = async || {
        count(
            admin,
            "SELECT count(*) FROM operator_event WHERE details->>'step'='9.hours'",
        )
        .await
    };
    let stage = match case {
        "lost" => "Hours-cut",
        "changed" => "none",
        "pause" | "race" => "Hours-drift",
        _ => panic!("unexpected case"),
    };
    fs::write("fault", stage).unwrap();
    let intervene = async {
        if stage != "Hours-drift" {
            return;
        }
        tokio::time::timeout(std::time::Duration::from_secs(6), async {
            while !fs::exists("preparing").unwrap() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert_eq!(records().await, 1);
            if case == "pause" {
                cp.pause_for_restore("restore_test").await.unwrap();
            } else {
                assert!(Box::pin(check()).await.is_err());
            }
            fs::remove_file("preparing").unwrap();
        })
        .await
        .unwrap();
    };
    let (result, ()) = tokio::join!(Box::pin(check()), Box::pin(intervene));
    fs::write("fault", "none").unwrap();
    let retry = Box::pin(check()).await;
    if case == "race" {
        assert_eq!(result.unwrap(), retry.unwrap());
        assert_eq!(records().await, 2);
    } else {
        assert!(result.is_err());
        assert!(retry.is_err());
        assert_eq!(records().await, 1);
        assert!(
            cp.resume_live_hours_on(id, Some(plan), endpoint)
                .await
                .is_err()
        );
    }
    let calls = fs::read_to_string("calls").unwrap();
    assert_eq!(calls.lines().filter(|v| *v == "Hours").count(), 1);
    assert_eq!(
        calls.lines().filter(|v| *v == "ReadHours").count(),
        usize::from(case == "race")
    );
}

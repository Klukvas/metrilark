//! Local socket ends instead of the launcher. Every status response
//! uses a separate real sampler connection and the production wire codec.
use super::*;

#[tokio::test]
#[ignore = "requires scripts/dev/restore_window_live.py and its isolated journal"]
async fn original_status_on_a_new_connection() {
    use std::env;
    let database = env::var("WINDOW_DATABASE").unwrap();
    let suffix = database.strip_prefix("step9_").unwrap();
    assert_eq!(
        Uuid::parse_str(suffix).unwrap().simple().to_string(),
        suffix
    );
    let options = sqlx::postgres::PgConnectOptions::new_without_pgpass()
        .host("127.0.0.1")
        .database(&database)
        .port(env::var("WINDOW_PORT").unwrap().parse().unwrap())
        .username("budget_sampler")
        .password(&env::var("WINDOW_PASSWORD").unwrap());
    let scenario = env::var("WINDOW_CASE").unwrap();
    let accepted = matches!(
        scenario.as_str(),
        "initial"
            | "advanced"
            | "restored"
            | "changed-last"
            | "missing-last"
            | "too-many"
            | "at-limit"
            | "empty"
    );
    let mut check = case();
    let origin = Origin {
        dataset_id: Uuid::from_u128(0x51),
        activation_id: Uuid::from_u128(0x52),
        epoch: 1,
    };
    let op = Uuid::from_u128(76);
    check.binding.operation_id = op;
    check.binding.target = origin;
    check.cut.origin = origin;
    check.checkpoint = serde_json::to_string(&(op, check.cut, None::<Uuid>, None::<Uuid>)).unwrap();
    check.status = derived_uuid("metrilark-live-window-v1", &[&check.checkpoint]);
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy_with(options.clone());
    counters::exercise(&check, &pool, &scenario).await;
    if scenario == "initial" {
        let baseline = LiveBaseline::capture(&options, op, origin).await.unwrap();
        assert_eq!(baseline.checkpoint().unwrap(), check.checkpoint);
        assert_eq!(baseline.receipt_id().unwrap(), check.status);
    } else if scenario == "replica" {
        assert!(matches!(
            LiveBaseline::capture(&options, op, origin).await,
            Err(Closed::SourceChanged)
        ));
    }
    let (mut actor, mut sampler) = UnixStream::pair().unwrap();
    let client = async {
        Challenge::ConfirmWindow {
            check: Box::new(check.clone()),
        }
        .send(&mut actor)
        .await?;
        if scenario == "trailing" {
            actor.write_all(b"x").await.unwrap();
        }
        check.receive(actor).await
    };
    let server = async {
        let binding = &check.binding;
        let Challenge::ConfirmWindow { check } =
            Challenge::read(&mut sampler, binding, Phase::Confirm).await?
        else {
            return Err(Closed::Session);
        };
        answer(sampler, &pool, binding, *check).await
    };
    let (client, server) = timeout(std::time::Duration::from_secs(8), async {
        tokio::join!(client, server)
    })
    .await
    .unwrap();
    assert_eq!(client.is_ok(), accepted, "actor {scenario} {client:?}");
    assert_eq!(server.is_ok(), accepted, "sampler {scenario} {server:?}");
    if matches!(
        scenario.as_str(),
        "regressed" | "different-operation" | "replica"
    ) {
        assert_eq!(server, Err(Closed::SourceChanged));
    }
}

//! Check 8: the seeded sample of raw's closed days, recounted against the
//! stored `agg_day` with the builder's own reader.
use super::fixture::{admin, build_day, clean_slate, day, login, no_floors, seed_raw};
use metrilark_ops::restore::verify::{AGG_DAYS, Outcome, run_agg_day_on, sample_days};
use metrilark_processing::registry::RegistrySnapshot;

const TAMPER: &str = "ALTER TABLE metrilark.agg_day UPDATE pageviews = pageviews + 1 WHERE project_id = {project:UUID}";
const REMOVE: &str = "ALTER TABLE metrilark.agg_day DELETE WHERE project_id = {project:UUID}";

async fn run() -> Outcome {
    run_agg_day_on(
        &login("builder"),
        &no_floors(),
        &RegistrySnapshot::default(),
        "restore-1",
        day(),
    )
    .await
}

fn mismatched_outcome(outcome: &Outcome) -> Option<String> {
    match outcome {
        Outcome::Failed { code, details } if *code == "agg_day_mismatch" => details["mismatched"]
            [0]["outcome"]
            .as_str()
            .map(str::to_owned),
        _ => None,
    }
}

#[tokio::test]
#[ignore = "needs the throwaway ClickHouse of this file's header"]
async fn restore_verify_agg_day_passes_on_a_built_day() {
    clean_slate().await;
    let seeded = seed_raw().await;
    build_day(&seeded).await;

    let sampled = sample_days(&login("builder"), "restore-1", day(), &no_floors())
        .await
        .expect("sample");
    assert_eq!(sampled, vec![seeded.project_day()]);
    match run().await {
        Outcome::Passed(details) => {
            assert_eq!(details["checked"], 1);
            assert_eq!(details["wanted"], AGG_DAYS);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
#[ignore = "needs the throwaway ClickHouse of this file's header"]
async fn restore_verify_agg_day_names_a_day_that_differs_from_raw() {
    clean_slate().await;
    let seeded = seed_raw().await;
    build_day(&seeded).await;
    admin()
        .query(TAMPER)
        .param("project", seeded.project)
        .execute()
        .await
        .expect("tamper");
    assert_eq!(
        mismatched_outcome(&run().await).as_deref(),
        Some("mismatch")
    );
}

#[tokio::test]
#[ignore = "needs the throwaway ClickHouse of this file's header"]
async fn restore_verify_agg_day_fails_a_closed_day_the_builder_never_stored() {
    clean_slate().await;
    let seeded = seed_raw().await;
    // Raw is there, the aggregate is not: drawn from raw, so it shows.
    assert_eq!(
        mismatched_outcome(&run().await).as_deref(),
        Some("missing_stored")
    );
    build_day(&seeded).await;
    admin()
        .query(REMOVE)
        .param("project", seeded.project)
        .execute()
        .await
        .expect("remove aggregate");
    assert_eq!(
        mismatched_outcome(&run().await).as_deref(),
        Some("missing_stored")
    );
}

#[tokio::test]
#[ignore = "needs the throwaway ClickHouse of this file's header"]
async fn restore_verify_agg_day_leaves_days_below_the_raw_floor_out() {
    clean_slate().await;
    let seeded = seed_raw().await;
    let floor = metrilark_ops::restore::cp_restore::ProjectFloors {
        project_id: seeded.project,
        raw: day().succ_opt(),
        agg: None,
    };
    let sampled = sample_days(&login("builder"), "restore-1", day(), &[floor])
        .await
        .expect("sample");
    assert!(sampled.is_empty(), "{sampled:?}");
}

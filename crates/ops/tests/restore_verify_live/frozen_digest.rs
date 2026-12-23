//! Check 9: the stored digest set against a recompute from `agg_day` and
//! `agg_dim_daily` with the freeze writer's readers and hash.
use super::fixture::{Seeded, admin, build_day, clean_slate, frozen_digest, login, seed_raw};
use metrilark_ops::restore::cp_restore::StoredDigest;
use metrilark_ops::restore::verify::{FrozenExclusions, FrozenSkips, Outcome, check_frozen_days};
use metrilark_processing::registry::RegistrySnapshot;

async fn stored(seeded: &Seeded) -> StoredDigest {
    let (totals, dim_hash) = frozen_digest(seeded).await;
    StoredDigest {
        project_id: seeded.project,
        environment_id: seeded.environment,
        analytic_date: super::fixture::day(),
        metrics_v: 1,
        visitors: totals.visitors,
        visits: totals.visits,
        pageviews: totals.pageviews,
        events: totals.events,
        dim_hash: dim_hash.to_vec(),
    }
}

async fn check(stored: StoredDigest) -> Outcome {
    let exclusions = FrozenExclusions::new(&RegistrySnapshot::default(), &[], &[]);
    check_frozen_days(
        &login("builder"),
        "restore-1",
        vec![stored],
        FrozenSkips::default(),
        &exclusions,
    )
    .await
}

fn problem(outcome: &Outcome) -> Option<String> {
    match outcome {
        Outcome::Failed { code, details } if *code == "frozen_digest_mismatch" => {
            details["mismatched"][0]["problem"]
                .as_str()
                .map(str::to_owned)
        }
        _ => None,
    }
}

#[tokio::test]
#[ignore = "needs the throwaway ClickHouse of this file's header"]
async fn restore_verify_frozen_digest_passes_when_clickhouse_still_matches() {
    clean_slate().await;
    let seeded = seed_raw().await;
    build_day(&seeded).await;
    match check(stored(&seeded).await).await {
        Outcome::Passed(details) => assert_eq!(details["checked"], 1),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
#[ignore = "needs the throwaway ClickHouse of this file's header"]
async fn restore_verify_frozen_digest_shows_a_store_from_another_moment() {
    clean_slate().await;
    let seeded = seed_raw().await;
    build_day(&seeded).await;
    let digest = stored(&seeded).await;

    let mut other_dimensions = digest.clone();
    other_dimensions.dim_hash = vec![7; 32];
    assert_eq!(
        problem(&check(other_dimensions).await).as_deref(),
        Some("dim_hash_differs")
    );

    admin()
        .query("ALTER TABLE metrilark.agg_day UPDATE pageviews = pageviews + 1 WHERE project_id = {project:UUID}")
        .param("project", seeded.project)
        .execute()
        .await
        .expect("tamper");
    assert_eq!(
        problem(&check(digest.clone()).await).as_deref(),
        Some("totals_differ")
    );

    admin()
        .query("ALTER TABLE metrilark.agg_day DELETE WHERE project_id = {project:UUID}")
        .param("project", seeded.project)
        .execute()
        .await
        .expect("remove aggregate");
    assert_eq!(
        problem(&check(digest).await).as_deref(),
        Some("agg_day_missing")
    );
}
